// SPDX-License-Identifier: Apache-2.0
//! Persistance transactionnelle des projets (`ReviseProject`/`ListProjects`/`GetProject`)
//! et des paramètres (`ReadSettings`/`SetSettings` : réserve Q-15 et politique de rétention Q-12).

use std::fs;
use std::path::{Component, Path};

use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unleash_domain::{CommandId, ProjectId, Revision, TimestampMs};
use unleash_protocol::ReasonCode;

use crate::budgets::{
    ControlReserveMode, ExecutionPoolParams, tx_configure_execution_pool,
    tx_global_execution_pool_id,
};
use crate::error::StoreError;
use crate::policies_secrets::{
    AlertSeverity, CallerAuthority, NewAlertSpec, record_alert_tx, require_security_admin,
};

/// Délai minimal de préavis (24 h = 86 400 000 ms) avant prise d'effet d'un raccourcissement Q-12.
pub const RETENTION_SHORTENING_NOTICE_MS: i64 = 86_400_000;

/// Source rattachée à un projet (dépôt, dossier documentaire, source distante).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSourceSpec {
    /// Nature de source (`directory`, `git`, `document_folder`, ...).
    pub kind: String,
    /// Chemin local ou URI validée.
    pub path_or_uri: String,
    /// Libellé affichable.
    pub label: String,
    /// Source en lecture seule.
    pub read_only: bool,
}

/// Dépôt Git rattaché optionnellement à un projet (un projet généraliste n'en requiert pas).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRepositorySpec {
    /// Identifiant du dépôt dans le projet.
    pub repo_id: String,
    /// Racine locale validée du dépôt.
    pub root_path: String,
    /// Branche par défaut éventuelle.
    pub default_branch: Option<String>,
}

/// Projection persistée d'un projet (`projects`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRecord {
    /// Identifiant du projet.
    pub project_id: ProjectId,
    /// Nom du projet.
    pub name: String,
    /// Description métier.
    pub description: String,
    /// Poids d'équité ordonnancement (1..=10).
    pub weight: i64,
    /// État (`active`, `archived`, ...).
    pub state: String,
    /// Racine locale principale optionnelle (aucune requise pour un projet généraliste).
    pub primary_root_path: Option<String>,
    /// Sources validées associées.
    pub sources: Vec<ProjectSourceSpec>,
    /// Dépôts associés éventuels.
    pub repositories: Vec<ProjectRepositorySpec>,
    /// Paramètres JSON typés associés au projet.
    pub settings_json: Value,
    /// Révision optimiste.
    pub revision: Revision,
    /// Date de création.
    pub created_at_ms: TimestampMs,
    /// Date de dernière mise à jour.
    pub updated_at_ms: TimestampMs,
}

/// Portée d'un agrégat `settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsScopeKind {
    /// Paramètres globaux utilisateur.
    User,
    /// Surcharges portées par un projet.
    Project,
    /// Surcharges portées par un dépôt.
    Repository,
    /// Surcharges portées par un workspace.
    Workspace,
}

impl SettingsScopeKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Repository => "repository",
            Self::Workspace => "workspace",
        }
    }
}

/// Configuration du pool global d'exécution et de la réserve de contrôle (Q-15 / ADR-13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPoolSettings {
    /// Nombre maximal d'exécutions simultanées C (1..=50, défaut 5).
    pub max_active_executions: u32,
    /// Mode de réserve contrôle (`soft` par défaut, `hard` seulement si C >= 2).
    pub control_reserve_mode: ControlReserveMode,
    /// Nombre d'unités réservées pour le contrôle (`1..=max(1, C/2)`).
    pub control_reserved_units: u32,
    /// Plafond de rafale contrôle (>= 1, défaut 2).
    pub control_burst_limit: u32,
    /// Délai d'escalade checkpoint en secondes (10..=600, défaut 60).
    pub checkpoint_escalation_s: u32,
    /// Poids projet par défaut (1..=10, défaut 1).
    pub project_weight: u32,
}

impl Default for ExecutionPoolSettings {
    fn default() -> Self {
        Self {
            max_active_executions: 5,
            control_reserve_mode: ControlReserveMode::Soft,
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
        }
    }
}

/// Classes d'artefacts gouvernées par la politique de rétention Q-12.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionClass {
    /// Réponses complètes de commandes (`>= 7 j`, jamais raccourcie rétroactivement).
    CommandReceipts,
    /// Payloads d'événements du journal métier (`>= 7 j`, tombstone sans suppression ligne).
    Events,
    /// Payloads et manifestations d'appels modèles (90 j par défaut).
    ModelPayloads,
    /// Sorties brutes d'outils et terminaux (30 j par défaut).
    ToolTerminalLogs,
    /// Captures, DOM et traces navigateur (30 j par défaut).
    BrowserArtifacts,
    /// Captures de travail non committé / dirty captures (30 j par défaut).
    DirtyCaptures,
    /// Révisions et observations d'automatisation (90 j par défaut).
    AutomationData,
    /// Copies locales de documents connecteurs (30 j par défaut).
    DocumentCopies,
    /// Artefacts temporaires d'export remis (7 j par défaut).
    ExportArtifacts,
    /// Journaux de diagnostic et télémétrie locale (30 j par défaut).
    LogsTelemetry,
    /// Classe générique par défaut (30 j).
    General,
}

impl RetentionClass {
    /// Représentation SQL canonique dans `object_records.retention_class`.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::CommandReceipts => "command_receipts",
            Self::Events => "events",
            Self::ModelPayloads => "model_payloads",
            Self::ToolTerminalLogs => "tool_terminal_logs",
            Self::BrowserArtifacts => "browser_artifacts",
            Self::DirtyCaptures => "dirty_captures",
            Self::AutomationData => "automation_data",
            Self::DocumentCopies => "document_copies",
            Self::ExportArtifacts => "export_artifacts",
            Self::LogsTelemetry => "logs_telemetry",
            Self::General => "general",
        }
    }

    pub(crate) fn parse(raw: &str) -> Self {
        match raw {
            "command_receipts" => Self::CommandReceipts,
            "events" => Self::Events,
            "model_payloads" => Self::ModelPayloads,
            "tool_terminal_logs" => Self::ToolTerminalLogs,
            "browser_artifacts" => Self::BrowserArtifacts,
            "dirty_captures" => Self::DirtyCaptures,
            "automation_data" => Self::AutomationData,
            "document_copies" => Self::DocumentCopies,
            "export_artifacts" => Self::ExportArtifacts,
            "logs_telemetry" => Self::LogsTelemetry,
            _ => Self::General,
        }
    }
}

/// Politique Q-12 (`unleash.retention.default.v1`) persistée dans `settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicySettings {
    /// Identifiant canonique de politique (`unleash.retention.default.v1`).
    pub policy_version: String,
    /// Fenêtre minimale des réponses de reçus (`>= 7`).
    pub command_receipts_min_days: u32,
    /// Fenêtre minimale avant tombstoning `events` (`>= 7`).
    pub events_min_days: u32,
    /// Rétention des payloads modèles (90 j).
    pub model_payloads_days: u32,
    /// Rétention des logs outils/terminaux (30 j).
    pub tool_terminal_logs_days: u32,
    /// Rétention des artefacts navigateur (30 j).
    pub browser_artifacts_days: u32,
    /// Rétention des captures non committées (30 j).
    pub dirty_captures_days: u32,
    /// Rétention des données d'automatisation (90 j).
    pub automation_data_days: u32,
    /// Rétention des copies locales de documents (30 j).
    pub document_copies_days: u32,
    /// Rétention des artefacts d'export (7 j).
    pub export_artifacts_days: u32,
    /// Rétention des journaux/télémétrie (30 j).
    pub logs_telemetry_days: u32,
    /// Nombre de sauvegardes locales quotidiennes conservées (7).
    pub local_backups_daily: u32,
    /// Nombre de sauvegardes locales hebdomadaires conservées (4).
    pub local_backups_weekly: u32,
    /// Borne maximale de rétention résiduelle dans la rotation des sauvegardes (35 j).
    pub max_backup_rotation_days: u32,
}

impl Default for RetentionPolicySettings {
    fn default() -> Self {
        Self {
            policy_version: "unleash.retention.default.v1".to_owned(),
            command_receipts_min_days: 7,
            events_min_days: 7,
            model_payloads_days: 90,
            tool_terminal_logs_days: 30,
            browser_artifacts_days: 30,
            dirty_captures_days: 30,
            automation_data_days: 90,
            document_copies_days: 30,
            export_artifacts_days: 7,
            logs_telemetry_days: 30,
            local_backups_daily: 7,
            local_backups_weekly: 4,
            max_backup_rotation_days: 35,
        }
    }
}

impl RetentionPolicySettings {
    /// Retourne la durée de rétention en jours pour une classe d'artefact donnée.
    #[must_use]
    pub const fn days_for_class(&self, class: RetentionClass) -> u32 {
        match class {
            RetentionClass::CommandReceipts => self.command_receipts_min_days,
            RetentionClass::Events => self.events_min_days,
            RetentionClass::ModelPayloads => self.model_payloads_days,
            RetentionClass::ToolTerminalLogs => self.tool_terminal_logs_days,
            RetentionClass::BrowserArtifacts => self.browser_artifacts_days,
            RetentionClass::DirtyCaptures => self.dirty_captures_days,
            RetentionClass::AutomationData => self.automation_data_days,
            RetentionClass::DocumentCopies => self.document_copies_days,
            RetentionClass::ExportArtifacts => self.export_artifacts_days,
            RetentionClass::LogsTelemetry | RetentionClass::General => self.logs_telemetry_days,
        }
    }
}

/// Configuration explicite d'un chemin d'analyseur (Q-13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyzerPathConfig {
    /// Langage ou identifiant d'analyseur (`rust`, `python`, `typescript`, ...).
    pub language: String,
    /// Chemin explicite validé de l'exécutable.
    pub executable_path: String,
    /// Origine déclarée (`project_explicit`, `toolchain`, `user_declared`).
    pub source: String,
}

/// Patch typé accepté par `SetSettings`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsPatch {
    /// Nouveau profil de pool d'exécution (Q-15).
    pub execution_pool: Option<ExecutionPoolSettings>,
    /// Nouvelle politique de rétention (Q-12).
    pub retention_policy: Option<RetentionPolicySettings>,
    /// Confirmation explicite de l'utilisateur requise lors d'un raccourcissement Q-12.
    pub confirm_retention_shortening: bool,
    /// Chemins d'analyseurs configurés explicitement (Q-13).
    pub analyzer_paths: Option<Vec<AnalyzerPathConfig>>,
    /// Paramètres typés complémentaires sans secrets.
    pub extra_typed: Option<Map<String, Value>>,
}

/// Raccourcissement Q-12 planifié avec préavis minimal de 24 h.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionShorteningNotice {
    /// Politique cible en attente d'entrée en vigueur.
    pub scheduled_policy: RetentionPolicySettings,
    /// Horodatage effectif (>= date de soumission + 24 h).
    pub effective_at_ms: TimestampMs,
    /// Champs concernés par le raccourcissement.
    pub shortened_fields: Vec<String>,
}

/// État complet retourné par `ReadSettings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsRecord {
    /// Portée lue.
    pub scope_kind: SettingsScopeKind,
    /// Identifiant de portée.
    pub scope_id: String,
    /// Révision optimiste de l'agrégat `settings`.
    pub revision: Revision,
    /// Paramètres effectifs du pool d'exécution (Q-15).
    pub execution_pool: ExecutionPoolSettings,
    /// Politique active de rétention (Q-12).
    pub retention_policy: RetentionPolicySettings,
    /// Raccourcissement planifié en attente de fin de préavis >= 24 h.
    pub pending_retention: Option<RetentionShorteningNotice>,
    /// Chemins d'analyseurs explicites (Q-13).
    pub analyzer_paths: Vec<AnalyzerPathConfig>,
    /// Historique des préférences de modèle du scope, versions retirées comprises.
    #[serde(default)]
    pub model_selection_bindings: Vec<crate::ModelSelectionBinding>,
    /// Historique des politiques de modèle du scope, versions révoquées comprises.
    #[serde(default)]
    pub model_policy_versions: Vec<crate::ModelPolicyVersion>,
    /// Champs typés additionnels.
    pub extra_typed: Map<String, Value>,
    /// Date de dernière mise à jour.
    pub updated_at_ms: TimestampMs,
    /// Acteur modificateur.
    pub updated_by_actor: String,
}

fn validate_project_directory_path(
    path_str: &str,
    require_writable: bool,
) -> Result<String, StoreError> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "chemin de racine projet vide ou invalide".to_owned(),
        });
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("racine projet '{trimmed}' doit être un chemin absolu"),
        });
    }
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: format!("chemin '{trimmed}' contient '..' interdit"),
                });
            }
            Component::Normal(part) if part == ".claude" => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: format!("chemin '{trimmed}' pointe dans .claude/ interdit"),
                });
            }
            _ => {}
        }
    }

    let meta = fs::metadata(path).map_err(|e| StoreError::InvalidArgument {
        reason: None,
        message: format!("racine projet '{trimmed}' inaccessible : {e}"),
    })?;
    if !meta.is_dir() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("racine projet '{trimmed}' n'est pas un répertoire"),
        });
    }
    if require_writable && meta.permissions().readonly() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("racine projet '{trimmed}' en lecture seule"),
        });
    }
    let canon = fs::canonicalize(path).map_err(|e| StoreError::InvalidArgument {
        reason: None,
        message: format!("échec de résolution canonique '{trimmed}' : {e}"),
    })?;
    for comp in canon.components() {
        if let Component::Normal(part) = comp
            && part == ".claude"
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("chemin canonique '{trimmed}' pointe dans .claude/ interdit"),
            });
        }
    }
    fs::read_dir(&canon).map_err(|e| StoreError::InvalidArgument {
        reason: None,
        message: format!("droits de lecture absents sur '{trimmed}' : {e}"),
    })?;
    Ok(trimmed.to_owned())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Mutation atomique ReviseProject avec validation stricte des chemins et révision"
)]
pub(crate) fn tx_revise_project(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    expected_rev: Revision,
    cmd_id: CommandId,
    project_id: ProjectId,
    name: &str,
    description: &str,
    weight: i64,
    primary_root_path: Option<&str>,
    sources: &[ProjectSourceSpec],
    repositories: &[ProjectRepositorySpec],
    settings_json: &Value,
) -> Result<Revision, StoreError> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "nom de projet vide interdit".to_owned(),
        });
    }
    if !(1..=10).contains(&weight) {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("poids projet {weight} hors [1..=10]"),
        });
    }

    let cur_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM projects WHERE project_id = ?1",
            [project_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;

    let Some(rev) = cur_rev else {
        return Err(StoreError::NotFound(format!("project {project_id}")));
    };
    let exp_i64 = i64::try_from(expected_rev.as_u64()).unwrap_or(i64::MAX);
    if rev != exp_i64 {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
            expected_revision: expected_rev,
            command_id: Some(cmd_id),
        });
    }

    let validated_primary = primary_root_path
        .map(|p| validate_project_directory_path(p, true))
        .transpose()?;

    for src in sources {
        if src.kind == "directory" || src.kind == "git" || src.kind == "local" {
            let _ = validate_project_directory_path(&src.path_or_uri, !src.read_only)?;
        }
    }
    for repo in repositories {
        if repo.repo_id.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "repo_id vide interdit".to_owned(),
            });
        }
        let _ = validate_project_directory_path(&repo.root_path, true)?;
    }

    let sources_str = serde_json::to_string(sources)?;
    let repos_str = serde_json::to_string(repositories)?;
    let settings_str = serde_json::to_string(settings_json)?;
    let next_rev = rev.saturating_add(1);

    tx.execute(
        "UPDATE projects
         SET name = ?1,
             description = ?2,
             weight = ?3,
             primary_root_path = ?4,
             sources_json = ?5,
             repositories_json = ?6,
             settings_json = ?7,
             revision = ?8,
             updated_at_ms = ?9
         WHERE project_id = ?10",
        rusqlite::params![
            trimmed_name,
            description,
            weight,
            validated_primary,
            sources_str,
            repos_str,
            settings_str,
            next_rev,
            now_ms.as_i64(),
            project_id.to_string()
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    Ok(Revision::new(u64::try_from(next_rev).unwrap_or(1)))
}

struct ProjectRow {
    pid_s: String,
    name: String,
    description: String,
    weight: i64,
    state: String,
    primary_root_path: Option<String>,
    sources_s: String,
    repos_s: String,
    settings_s: String,
    rev: i64,
    created_ms: i64,
    updated_ms: i64,
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        pid_s: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        weight: row.get(3)?,
        state: row.get(4)?,
        primary_root_path: row.get(5)?,
        sources_s: row.get(6)?,
        repos_s: row.get(7)?,
        settings_s: row.get(8)?,
        rev: row.get(9)?,
        created_ms: row.get(10)?,
        updated_ms: row.get(11)?,
    })
}

fn build_project_record(row: ProjectRow) -> Result<ProjectRecord, StoreError> {
    let ProjectRow {
        pid_s,
        name,
        description,
        weight,
        state,
        primary_root_path,
        sources_s,
        repos_s,
        settings_s,
        rev,
        created_ms,
        updated_ms,
    } = row;
    let project_id = pid_s.parse::<ProjectId>()?;
    let sources: Vec<ProjectSourceSpec> = serde_json::from_str(&sources_s)?;
    let repositories: Vec<ProjectRepositorySpec> = serde_json::from_str(&repos_s)?;
    let settings_json: Value = serde_json::from_str(&settings_s)?;
    Ok(ProjectRecord {
        project_id,
        name,
        description,
        weight,
        state,
        primary_root_path,
        sources,
        repositories,
        settings_json,
        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
        created_at_ms: TimestampMs::new(created_ms),
        updated_at_ms: TimestampMs::new(if updated_ms == 0 {
            created_ms
        } else {
            updated_ms
        }),
    })
}

pub(crate) fn list_projects_conn(conn: &Connection) -> Result<Vec<ProjectRecord>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, name, description, weight, state, primary_root_path,
                    sources_json, repositories_json, settings_json, revision,
                    created_at_ms, updated_at_ms
             FROM projects ORDER BY created_at_ms ASC, project_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], map_project_row)
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(build_project_record(
            item.map_err(StoreError::from_rusqlite)?,
        )?);
    }
    Ok(out)
}

pub(crate) fn get_project_conn(
    conn: &Connection,
    project_id: ProjectId,
) -> Result<ProjectRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT project_id, name, description, weight, state, primary_root_path,
                    sources_json, repositories_json, settings_json, revision,
                    created_at_ms, updated_at_ms
             FROM projects WHERE project_id = ?1",
            [project_id.to_string()],
            map_project_row,
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    let Some(t) = row else {
        return Err(StoreError::NotFound(format!("project {project_id}")));
    };
    build_project_record(t)
}

fn validate_retention_policy(pol: &RetentionPolicySettings) -> Result<(), StoreError> {
    if pol.policy_version.trim().is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "policy_version de rétention vide interdit".to_owned(),
        });
    }
    if pol.command_receipts_min_days < 7 || pol.events_min_days < 7 {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "les fenêtres minimales command_receipts et events ne peuvent pas descendre sous 7 jours (ADR-02 / Q-12)".to_owned(),
        });
    }
    if pol.model_payloads_days == 0
        || pol.tool_terminal_logs_days == 0
        || pol.browser_artifacts_days == 0
        || pol.dirty_captures_days == 0
        || pol.automation_data_days == 0
        || pol.document_copies_days == 0
        || pol.export_artifacts_days == 0
        || pol.logs_telemetry_days == 0
        || pol.local_backups_daily == 0
        || pol.local_backups_weekly == 0
        || pol.max_backup_rotation_days == 0
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "les durées et compteurs Q-12 doivent être strictement positifs".to_owned(),
        });
    }
    Ok(())
}

fn detect_retention_shortening(
    current: &RetentionPolicySettings,
    next: &RetentionPolicySettings,
) -> Vec<String> {
    let mut shortened = Vec::new();
    let checks = [
        (
            "command_receipts_min_days",
            next.command_receipts_min_days < current.command_receipts_min_days,
        ),
        (
            "events_min_days",
            next.events_min_days < current.events_min_days,
        ),
        (
            "model_payloads_days",
            next.model_payloads_days < current.model_payloads_days,
        ),
        (
            "tool_terminal_logs_days",
            next.tool_terminal_logs_days < current.tool_terminal_logs_days,
        ),
        (
            "browser_artifacts_days",
            next.browser_artifacts_days < current.browser_artifacts_days,
        ),
        (
            "dirty_captures_days",
            next.dirty_captures_days < current.dirty_captures_days,
        ),
        (
            "automation_data_days",
            next.automation_data_days < current.automation_data_days,
        ),
        (
            "document_copies_days",
            next.document_copies_days < current.document_copies_days,
        ),
        (
            "export_artifacts_days",
            next.export_artifacts_days < current.export_artifacts_days,
        ),
        (
            "logs_telemetry_days",
            next.logs_telemetry_days < current.logs_telemetry_days,
        ),
        (
            "local_backups_daily",
            next.local_backups_daily < current.local_backups_daily,
        ),
        (
            "local_backups_weekly",
            next.local_backups_weekly < current.local_backups_weekly,
        ),
        (
            "max_backup_rotation_days",
            next.max_backup_rotation_days < current.max_backup_rotation_days,
        ),
    ];
    for (name, is_shorter) in checks {
        if is_shorter {
            shortened.push(name.to_owned());
        }
    }
    shortened
}

pub(crate) fn validate_execution_pool_q15(pool: &ExecutionPoolSettings) -> Result<(), StoreError> {
    if !(1..=50).contains(&pool.max_active_executions) {
        return Err(StoreError::ControlReserveIncoherent(format!(
            "max_active_executions {} hors [1..=50]",
            pool.max_active_executions
        )));
    }
    let max_reserve = (pool.max_active_executions / 2).max(1);
    if pool.control_reserved_units < 1 || pool.control_reserved_units > max_reserve {
        return Err(StoreError::ControlReserveIncoherent(format!(
            "control_reserved_units={} hors [1..={max_reserve}] pour C={}",
            pool.control_reserved_units, pool.max_active_executions
        )));
    }
    if pool.control_reserve_mode == ControlReserveMode::Hard && pool.max_active_executions < 2 {
        return Err(StoreError::ControlReserveIncoherent(
            "control_reserve_mode=hard exige max_active_executions >= 2".to_owned(),
        ));
    }
    if pool.control_burst_limit < 1 {
        return Err(StoreError::ControlReserveIncoherent(
            "control_burst_limit doit être >= 1".to_owned(),
        ));
    }
    if !(10..=600).contains(&pool.checkpoint_escalation_s) {
        return Err(StoreError::ControlReserveIncoherent(format!(
            "checkpoint_escalation_s {} hors [10..=600]",
            pool.checkpoint_escalation_s
        )));
    }
    if !(1..=10).contains(&pool.project_weight) {
        return Err(StoreError::ControlReserveIncoherent(format!(
            "project_weight {} hors [1..=10]",
            pool.project_weight
        )));
    }
    Ok(())
}

fn validate_analyzer_paths(paths: &[AnalyzerPathConfig]) -> Result<(), StoreError> {
    for entry in paths {
        if entry.language.trim().is_empty() || entry.executable_path.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "configuration analyseur incomplète (langage/chemin requis)".to_owned(),
            });
        }
    }
    Ok(())
}

fn parse_settings_row(
    scope_kind: SettingsScopeKind,
    scope_id: &str,
    now_ms: TimestampMs,
    row: (
        i64,
        String,
        String,
        Option<String>,
        Option<i64>,
        String,
        String,
        String,
        String,
        i64,
        String,
    ),
) -> Result<SettingsRecord, StoreError> {
    let (
        rev,
        pool_s,
        ret_s,
        pending_ret_s,
        pending_eff_opt,
        analyzers_s,
        bindings_s,
        policies_s,
        extra_s,
        updated_at,
        updated_by_actor,
    ) = row;
    let execution_pool: ExecutionPoolSettings = serde_json::from_str(&pool_s)?;
    let mut retention_policy: RetentionPolicySettings = serde_json::from_str(&ret_s)?;
    let mut pending_retention = None;

    if let (Some(p_str), Some(eff_ms)) = (pending_ret_s, pending_eff_opt) {
        let scheduled: RetentionPolicySettings = serde_json::from_str(&p_str)?;
        if now_ms.as_i64() >= eff_ms {
            retention_policy = scheduled;
        } else {
            let shortened_fields = detect_retention_shortening(&retention_policy, &scheduled);
            pending_retention = Some(RetentionShorteningNotice {
                scheduled_policy: scheduled,
                effective_at_ms: TimestampMs::new(eff_ms),
                shortened_fields,
            });
        }
    }

    let analyzer_paths: Vec<AnalyzerPathConfig> = serde_json::from_str(&analyzers_s)?;
    let extra_typed: Map<String, Value> = serde_json::from_str(&extra_s)?;

    Ok(SettingsRecord {
        scope_kind,
        scope_id: scope_id.to_owned(),
        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
        execution_pool,
        retention_policy,
        pending_retention,
        analyzer_paths,
        model_selection_bindings: serde_json::from_str(&bindings_s)?,
        model_policy_versions: crate::model_policy_versions::parse(&policies_s)?,
        extra_typed,
        updated_at_ms: TimestampMs::new(updated_at),
        updated_by_actor,
    })
}

/// Lit les paramètres typés d'une portée, en synthétisant les défauts Q-15/Q-12 si vierge.
///
/// La requête ne lit que les colonnes que porte le schéma de la connexion : l'historique des
/// politiques de modèle (REQ-MODEL-002) n'existe qu'à partir de V021 et se lit vide avant.
///
/// # Errors
/// Retourne [`StoreError`] si la version de schéma, la ligne ou ses colonnes sont illisibles.
pub(crate) fn read_settings_conn(
    conn: &Connection,
    now_ms: TimestampMs,
    scope_kind: SettingsScopeKind,
    scope_id: &str,
) -> Result<SettingsRecord, StoreError> {
    let policy_history = crate::model_policy_versions::history_column(conn)?;
    let sql = format!(
        "SELECT revision, execution_pool_json, retention_policy_json,
                pending_retention_policy_json, pending_effective_at_ms,
                analyzer_paths_json, model_selection_bindings_json,
                {policy_history}, extra_typed_json,
                updated_at_ms, updated_by_actor
         FROM settings WHERE scope_kind = ?1 AND scope_id = ?2"
    );
    #[expect(
        clippy::type_complexity,
        reason = "Tuple SQLite temporaire projeté en SettingsRecord"
    )]
    let row: Option<(
        i64,
        String,
        String,
        Option<String>,
        Option<i64>,
        String,
        String,
        String,
        String,
        i64,
        String,
    )> = conn
        .query_row(
            &sql,
            rusqlite::params![scope_kind.as_str(), scope_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;

    match row {
        Some(t) => parse_settings_row(scope_kind, scope_id, now_ms, t),
        None => Ok(SettingsRecord {
            scope_kind,
            scope_id: scope_id.to_owned(),
            revision: Revision::INITIAL,
            execution_pool: ExecutionPoolSettings::default(),
            retention_policy: RetentionPolicySettings::default(),
            pending_retention: None,
            analyzer_paths: vec![],
            model_selection_bindings: vec![],
            model_policy_versions: vec![],
            extra_typed: Map::new(),
            updated_at_ms: TimestampMs::new(0),
            updated_by_actor: "system".to_owned(),
        }),
    }
}

pub(crate) fn resolve_effective_retention_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    scope_kind: &str,
    scope_id: &str,
) -> Result<RetentionPolicySettings, StoreError> {
    let row: Option<(String, Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT retention_policy_json, pending_retention_policy_json, pending_effective_at_ms
             FROM settings WHERE scope_kind = ?1 AND scope_id = ?2",
            rusqlite::params![scope_kind, scope_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;

    let Some((active_json, pending_opt, eff_opt)) = row else {
        return Ok(RetentionPolicySettings::default());
    };
    let active: RetentionPolicySettings = serde_json::from_str(&active_json)?;
    if let (Some(p_json), Some(eff_ms)) = (pending_opt, eff_opt)
        && now_ms.as_i64() >= eff_ms
    {
        let promoted: RetentionPolicySettings = serde_json::from_str(&p_json)?;
        tx.execute(
            "UPDATE settings
             SET retention_policy_json = ?1,
                 pending_retention_policy_json = NULL,
                 pending_effective_at_ms = NULL,
                 updated_at_ms = ?2
             WHERE scope_kind = ?3 AND scope_id = ?4",
            rusqlite::params![p_json, now_ms.as_i64(), scope_kind, scope_id],
        )
        .map_err(StoreError::from_rusqlite)?;
        return Ok(promoted);
    }
    Ok(active)
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Mutation atomique SetSettings : Q-15 + Q-12 + synchro capacity_pools + alerte préavis"
)]
pub(crate) fn tx_set_settings(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    expected_rev: Revision,
    cmd_id: CommandId,
    scope_kind: SettingsScopeKind,
    scope_id: &str,
    caller: &CallerAuthority,
    patch: &SettingsPatch,
    id_generator: &dyn unleash_domain::IdGeneratorPort,
) -> Result<Revision, StoreError> {
    require_security_admin(caller, "SetSettings")?;
    let trimmed_scope = scope_id.trim();
    if trimmed_scope.is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "scope_id des paramètres vide interdit".to_owned(),
        });
    }

    if scope_kind == SettingsScopeKind::Project {
        let project_id = trimmed_scope.parse::<ProjectId>()?;
        let exists: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE project_id = ?1",
                [project_id.to_string()],
                |row| row.get(0),
            )
            .map_err(StoreError::from_rusqlite)?;
        if exists != 1 {
            return Err(StoreError::NotFound(format!("project {project_id}")));
        }
    }

    let current = read_settings_conn(tx, now_ms, scope_kind, trimmed_scope)?;
    if current.revision != expected_rev {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: expected_rev,
            command_id: Some(cmd_id),
        });
    }

    let next_pool = match patch.execution_pool.as_ref() {
        Some(p) => {
            validate_execution_pool_q15(p)?;
            p.clone()
        }
        None => current.execution_pool.clone(),
    };

    if patch.execution_pool.is_some() && scope_kind == SettingsScopeKind::User {
        let pool_id = tx_global_execution_pool_id(tx)?
            .unwrap_or_else(|| ExecutionPoolParams::default().pool_id);
        tx_configure_execution_pool(
            tx,
            &ExecutionPoolParams {
                pool_id,
                requested_limit: i64::from(next_pool.max_active_executions),
                control_reserve_mode: next_pool.control_reserve_mode,
                control_reserved_units: i64::from(next_pool.control_reserved_units),
                control_burst_limit: i64::from(next_pool.control_burst_limit),
                checkpoint_escalation_s: i64::from(next_pool.checkpoint_escalation_s),
            },
        )?;
    }

    let mut next_active_ret = current.retention_policy.clone();
    let mut next_pending_json: Option<String> = current
        .pending_retention
        .as_ref()
        .map(|n| serde_json::to_string(&n.scheduled_policy))
        .transpose()?;
    let mut next_pending_eff_ms: Option<i64> = current
        .pending_retention
        .as_ref()
        .map(|n| n.effective_at_ms.as_i64());

    if let Some(ref candidate_ret) = patch.retention_policy {
        validate_retention_policy(candidate_ret)?;
        let shortened = detect_retention_shortening(&current.retention_policy, candidate_ret);
        if shortened.is_empty() {
            next_active_ret = candidate_ret.clone();
            next_pending_json = None;
            next_pending_eff_ms = None;
        } else {
            if !patch.confirm_retention_shortening {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: format!(
                        "raccourcissement de rétention ({}) requiert confirmation explicite et préavis >= 24h",
                        shortened.join(", ")
                    ),
                });
            }
            let effective_ms = now_ms
                .as_i64()
                .saturating_add(RETENTION_SHORTENING_NOTICE_MS);
            next_pending_json = Some(serde_json::to_string(candidate_ret)?);
            next_pending_eff_ms = Some(effective_ms);
            record_alert_tx(
                tx,
                now_ms,
                &NewAlertSpec {
                    alert_id: format!("ret-shorten-{}-{}", scope_kind.as_str(), trimmed_scope),
                    kind: "retention_warning".to_owned(),
                    severity: AlertSeverity::Warning,
                    blocking: false,
                    project_id: (scope_kind == SettingsScopeKind::Project)
                        .then(|| trimmed_scope.parse::<ProjectId>().ok())
                        .flatten(),
                    subject_kind: "settings".to_owned(),
                    subject_id: trimmed_scope.to_owned(),
                    title: "Raccourcissement de rétention planifié (préavis 24h)".to_owned(),
                    summary: format!(
                        "Champs raccourcis : {} (entrée en vigueur différée de 24h)",
                        shortened.join(", ")
                    ),
                    reason_code: None,
                    evidence_ref: None,
                    allowed_operations: vec!["ReadSettings".to_owned(), "PurgeHistory".to_owned()],
                },
            )?;
        }
    }

    let next_analyzers = match patch.analyzer_paths.as_ref() {
        Some(paths) => {
            validate_analyzer_paths(paths)?;
            paths.clone()
        }
        None => current.analyzer_paths,
    };
    let mut next_extra = patch
        .extra_typed
        .clone()
        .unwrap_or_else(|| current.extra_typed.clone());
    // Other settings patches must not silently erase an accepted terminal profile.
    if !next_extra.contains_key("terminal_runtime")
        && let Some(old) = current.extra_typed.get("terminal_runtime")
    {
        next_extra.insert("terminal_runtime".into(), old.clone());
    }
    let prepared = next_extra.remove("__terminal_prepared");
    if patch
        .extra_typed
        .as_ref()
        .is_some_and(|extra| extra.contains_key("terminal_runtime"))
    {
        let raw =
            next_extra
                .get("terminal_runtime")
                .ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: "terminal configuration missing".into(),
                })?;
        if scope_kind != SettingsScopeKind::User || trimmed_scope != "default" {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "terminal runtime requires user/default".into(),
            });
        }
        let config: crate::terminal_allocations::TerminalRuntimeSettings =
            serde_json::from_value(raw.clone())?;
        let prepared: Vec<crate::terminal_allocations::PreparedTerminalEnvironment> =
            serde_json::from_value(prepared.ok_or_else(|| StoreError::InvalidArgument {
                reason: None,
                message: "terminal preparation missing".into(),
            })?)?;
        crate::terminal_allocations::configure_runtime_tx(
            tx,
            now_ms,
            &config,
            current.extra_typed.get("terminal_runtime"),
            &prepared,
            cmd_id,
            id_generator,
        )?;
    }

    let next_rev = current.revision.as_u64().saturating_add(1);
    let next_rev_i64 = i64::try_from(next_rev).unwrap_or(1);

    let pool_json = serde_json::to_string(&next_pool)?;
    let ret_json = serde_json::to_string(&next_active_ret)?;
    let analyzers_json = serde_json::to_string(&next_analyzers)?;
    let extra_json = serde_json::to_string(&next_extra)?;

    tx.execute(
        "INSERT INTO settings
         (scope_kind, scope_id, revision, execution_pool_json, retention_policy_version,
          retention_policy_json, pending_retention_policy_json, pending_effective_at_ms,
          analyzer_paths_json, model_selection_bindings_json, extra_typed_json,
          updated_at_ms, updated_by_actor)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', ?10, ?11, ?12)
         ON CONFLICT(scope_kind, scope_id) DO UPDATE SET
           revision = excluded.revision,
           execution_pool_json = excluded.execution_pool_json,
           retention_policy_version = excluded.retention_policy_version,
           retention_policy_json = excluded.retention_policy_json,
           pending_retention_policy_json = excluded.pending_retention_policy_json,
           pending_effective_at_ms = excluded.pending_effective_at_ms,
           analyzer_paths_json = excluded.analyzer_paths_json,
           extra_typed_json = excluded.extra_typed_json,
           updated_at_ms = excluded.updated_at_ms,
           updated_by_actor = excluded.updated_by_actor",
        rusqlite::params![
            scope_kind.as_str(),
            trimmed_scope,
            next_rev_i64,
            pool_json,
            next_active_ret.policy_version,
            ret_json,
            next_pending_json,
            next_pending_eff_ms,
            analyzers_json,
            extra_json,
            now_ms.as_i64(),
            caller.actor_id.as_str()
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    let _ = ReasonCode::ControlReserveIncoherent;
    Ok(Revision::new(next_rev))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CallerAuthority, CallerRole, ModelPolicyVersionChange, StoreConfig, StoreError,
        UnleashStore, WriteCriticality,
    };
    use serde_json::json;
    use unleash_domain::{ActorId, CommandId, ReceiptId, RequestId, Revision};
    use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReasonCode};

    /// T-F012-002 / AC-F012-002 / REQ-MODEL-002 : les réglages se lisent sur tout schéma qui porte
    /// `settings`, de V003 à la version courante. L'historique des politiques de modèle, dont la
    /// colonne naît en V021, y est vide tant que le schéma ne la porte pas.
    #[test]
    fn t_f012_002_reads_settings_on_every_schema_with_an_empty_policy_history_before_v021() {
        // Métadonnées libres héritées : elles ne constituent pas une autorité de modèle.
        let legacy = r#"{"model_policy_versions":[{"policy_id":"legacy-metadata"}]}"#;
        for schema in 3..=crate::migrations::CURRENT_SCHEMA_VERSION {
            let directory = unleash_testkit::local_test_dir("f012-settings-history").unwrap();
            let mut config = StoreConfig::new(directory.path());
            config.max_supported_schema_version = schema;
            let store = UnleashStore::open(config).unwrap();
            assert_eq!(store.daemon_state().unwrap().schema_version, schema);
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO settings (scope_kind, scope_id, revision, execution_pool_json,
                             retention_policy_json, extra_typed_json, updated_at_ms, updated_by_actor)
                         VALUES ('user', 'default', 7, ?1, ?2, ?3, ?4, 'fixture')",
                        rusqlite::params![
                            serde_json::to_string(&ExecutionPoolSettings::default())?,
                            serde_json::to_string(&RetentionPolicySettings::default())?,
                            legacy,
                            now.as_i64(),
                        ],
                    )?;
                    Ok(())
                })
                .unwrap();

            let settings = store
                .read_settings(SettingsScopeKind::User, "default")
                .unwrap_or_else(|error| panic!("schéma V{schema:03} : {error}"));
            assert_eq!(settings.revision, Revision::new(7), "schéma V{schema:03}");
            assert_eq!(
                settings.extra_typed,
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(legacy).unwrap(),
                "schéma V{schema:03}"
            );
            assert!(
                settings.model_policy_versions.is_empty(),
                "schéma V{schema:03}"
            );
            store.shutdown().unwrap();
        }
    }

    /// Dernier schéma qui ne porte pas `settings.model_policy_history_json`.
    const BEFORE_HISTORY: i64 = crate::model_policy_versions::HISTORY_SCHEMA_VERSION - 1;

    /// Ouvre un magasin sur le schéma `schema`, y engage une ligne de réglages `user/default`
    /// (révision 7), exécute `test`, puis ferme le magasin.
    fn with_settings_on_schema<R>(schema: i64, test: impl FnOnce(&UnleashStore) -> R) -> R {
        let directory = unleash_testkit::local_test_dir("f012-policy-history").unwrap();
        let mut config = StoreConfig::new(directory.path());
        config.max_supported_schema_version = schema;
        let store = UnleashStore::open(config).unwrap();
        assert_eq!(store.daemon_state().unwrap().schema_version, schema);
        store
            .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
                tx.execute(
                    "INSERT INTO settings (scope_kind, scope_id, revision, execution_pool_json,
                         retention_policy_json, extra_typed_json, updated_at_ms, updated_by_actor)
                         VALUES ('user', 'default', 7, ?1, ?2, '{}', ?3, 'fixture')",
                    rusqlite::params![
                        serde_json::to_string(&ExecutionPoolSettings::default())?,
                        serde_json::to_string(&RetentionPolicySettings::default())?,
                        now.as_i64(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        let outcome = test(&store);
        store.shutdown().unwrap();
        outcome
    }

    /// Engage `change` dans l'historique de `user/default` comme le fait une commande
    /// `SetSettings` d'un décideur humain, dans une transaction du writer.
    fn append_policy_fact(
        store: &UnleashStore,
        change: ModelPolicyVersionChange,
    ) -> Result<(), StoreError> {
        use crate::model_policy_versions::PolicyEdit;

        let actor = ActorId::new("user:policy.fixture").unwrap();
        let caller = CallerAuthority {
            actor_id: actor.clone(),
            role: CallerRole::HumanOperator,
        };
        let generation = store.active_authority_generation().unwrap();
        let envelope = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xF012_0021),
            command_id: CommandId::from_u128(0xF012_0021),
            authority_generation: generation,
            actor_ref: Some(actor.to_string()),
            project_id: None,
            aggregate_id: generation.as_uuid(),
            expected_revision: Revision::new(7),
            command_type: "SetSettings".to_owned(),
            payload: serde_json::Map::new(),
        };
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            crate::model_policy_versions::append_tx(
                tx,
                (SettingsScopeKind::User, "default"),
                PolicyEdit {
                    command: &envelope,
                    caller: &caller,
                    receipt_id: ReceiptId::from_u128(0xF012_0022),
                },
                &change,
            )
        })
    }

    fn is_conflict(refused: &Result<(), StoreError>) -> bool {
        matches!(
            refused,
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ModelConfigurationConflict),
                ..
            })
        )
    }

    fn is_contract_refusal(refused: &Result<(), StoreError>) -> bool {
        matches!(
            refused,
            Err(StoreError::ContractViolation { reason: None, .. })
        )
    }

    /// T-F012-002 / AC-F012-002 / REQ-MODEL-002 : avant V021, l'historique des politiques de modèle
    /// se lit vide — une révocation y est refusée comme sur un historique V021 vierge — au lieu
    /// d'échouer sur une colonne que le schéma ne porte pas.
    #[test]
    fn t_f012_002_model_policy_history_reads_empty_before_v021() {
        let patch = json!({"operation": "revoke", "policy_id": "policy.fixture", "version": 1});
        let revoke: ModelPolicyVersionChange = serde_json::from_value(patch).unwrap();
        for schema in [BEFORE_HISTORY, BEFORE_HISTORY + 1] {
            with_settings_on_schema(schema, |store| {
                let refused = append_policy_fact(store, revoke.clone());
                assert!(is_conflict(&refused), "schéma V{schema:03} : {refused:?}");
            });
        }
    }

    /// T-F012-002 / AC-F012-002 / REQ-MODEL-002 : avant V021, un fait de politique de modèle ne peut
    /// pas être engagé — refus typé avant tout effet, jamais un succès sans historique ; depuis
    /// V021, il s'engage et se relit.
    #[test]
    fn t_f012_002_model_policy_fact_is_refused_before_v021_and_engaged_since() {
        let patch = json!({
            "operation": "publish",
            "policy_id": "policy.fixture",
            "allowed_profiles": [],
            "allowed_capabilities": ["text"],
            "fallback_profiles": [],
            "limits": {
                "max_llm_calls": 1,
                "max_output_tokens": 128,
                "max_cost_microusd": 10000,
                "max_duration_seconds": 60
            }
        });
        let publish: ModelPolicyVersionChange = serde_json::from_value(patch).unwrap();

        with_settings_on_schema(BEFORE_HISTORY, |store| {
            let refused = append_policy_fact(store, publish.clone());
            assert!(is_contract_refusal(&refused), "{refused:?}");
            let settings = store
                .read_settings(SettingsScopeKind::User, "default")
                .unwrap();
            assert_eq!(settings.revision, Revision::new(7));
            assert!(settings.model_policy_versions.is_empty());
        });

        with_settings_on_schema(BEFORE_HISTORY + 1, |store| {
            append_policy_fact(store, publish.clone()).unwrap();
            let settings = store
                .read_settings(SettingsScopeKind::User, "default")
                .unwrap();
            let versions = serde_json::to_value(&settings.model_policy_versions).unwrap();
            assert_eq!(versions.as_array().map(Vec::len), Some(1));
            assert_eq!(
                versions.pointer("/0/policy_id"),
                Some(&json!("policy.fixture"))
            );
            assert_eq!(versions.pointer("/0/version"), Some(&json!(1)));
        });
    }
}
