// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-C2 — attente scellée (`ExpectedTestExecution`, `SealedExecutionBinding`),
//! projection d'observation (`TestExecutionObservation`) et évaluation de
//! `test_execution_matches` (REQ-CONTRACT-005).

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;
use unleash_domain::Sha256Digest;

use super::definition::{canonical_rfc8785_sha256, validate_identifier};
use super::parsers::{CaseCounts, ParseState, ParsedTestReport};
use super::verdict::VerdictStatus;

const MAX_SAFE_JSON_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_STRING_ID_BYTES: usize = 256;

mod hex_sha256 {
    use super::{Deserialize, Deserializer, Serializer, Sha256Digest, de};

    pub(super) fn serialize<S>(digest: &Sha256Digest, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&digest.hex())
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Sha256Digest, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Sha256Digest::parse_hex(&raw).map_err(de::Error::custom)
    }
}

/// Nature du snapshot immuable désigné par [`SubjectRef`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    /// Arbre Git cohérent (`capture_consistency=git_tree_coherent`).
    GitTree,
    /// Snapshot source générique (dirty, fichier ou ressource).
    SourceSnapshot,
    /// Révision immuable de données (`AutomationDataRevision`).
    DataSnapshot,
}

/// Référence complète d'un snapshot résolu par le serveur.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRef {
    /// Catégorie du snapshot.
    pub kind: SnapshotKind,
    /// Identifiant résolu (`version_id`, jamais un OID Git nu).
    pub id: String,
    /// Empreinte SHA-256 hexadécimale du manifeste canonique.
    #[serde(with = "hex_sha256")]
    pub sha256: Sha256Digest,
}

/// Référence complète et exacte d'un sujet (`expected-test-execution.schema.json#/$defs/subject`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectRef {
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Révision exacte du sujet.
    pub subject_revision: u64,
    /// Identifiant de la portée.
    pub scope_id: String,
    /// Révision exacte de la portée.
    pub scope_revision: u64,
    /// Snapshot associé.
    pub snapshot_ref: SnapshotRef,
}

/// Couple identifiant canonique + version entière (>= 1).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionedId {
    /// Identifiant canonique (`^[a-z0-9]+(?:[._-][a-z0-9]+)*$`).
    pub id: String,
    /// Version (>= 1).
    pub version: u64,
}

/// Référence exacte adressée par contenu (`id`, `version`, `sha256`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactRef {
    /// Identifiant de la référence.
    pub id: String,
    /// Version (>= 1).
    pub version: u64,
    /// Empreinte SHA-256 hexadécimale canonique.
    #[serde(with = "hex_sha256")]
    pub sha256: Sha256Digest,
}

/// Origine autoritaire ayant produit une attente d'exécution.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityKind {
    /// Contrat épinglé.
    Contract,
    /// Plan d'exécution accepté.
    ExecutionPlan,
    /// Mandat de mission.
    MissionMandate,
}

/// Référence vers la source autoritaire d'un [`ExpectedTestExecution`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityRef {
    /// Nature de l'autorité.
    pub kind: AuthorityKind,
    /// Identifiant de l'autorité.
    pub id: String,
    /// Version (>= 1).
    pub version: u64,
    /// Empreinte SHA-256 hexadécimale.
    #[serde(with = "hex_sha256")]
    pub sha256: Sha256Digest,
}

/// Description complète de la commande attendue ou observée (`#/$defs/command`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    /// Outil d'exécution autorisé.
    pub tool_ref: VersionedId,
    /// Empreinte SHA-256 des arguments exacts.
    #[serde(with = "hex_sha256")]
    pub argv_sha256: Sha256Digest,
    /// Identité canonique du répertoire de travail.
    pub cwd_resource_id: String,
    /// Profil d'environnement pertinent et exclusions.
    pub environment_profile_ref: ExactRef,
    /// Empreinte SHA-256 de l'environnement observé/attendu.
    #[serde(with = "hex_sha256")]
    pub environment_sha256: Sha256Digest,
    /// Suite de tests attendue.
    pub suite_ref: ExactRef,
    /// Parseur versionné exigé.
    pub parser_ref: VersionedId,
}

/// Politique normative de résultat exigée par [`ExpectedTestExecution`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultPolicy {
    /// Code de sortie attendu du processus `exited`.
    pub expected_exit_code: i32,
    /// Nombre minimal de cas de tests exigé (`1..=1_000_000`).
    pub min_cases: u32,
    /// Exige que tous les cas soient réussis (`passed == total`, `failed == 0`, `skipped == 0`).
    pub require_all_passed: bool,
}

/// Attente autoritaire matérialisée avant effet (`unleash.expected-test-execution.v1`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTestExecution {
    /// Version du schéma (`unleash.expected-test-execution.v1`).
    pub schema_version: String,
    /// Identifiant de l'attente.
    pub expectation_id: String,
    /// Version de l'attente (>= 1).
    pub version: u64,
    /// Source autoritaire ayant fixé cette attente.
    pub authority_ref: AuthorityRef,
    /// Sujet et snapshot exacts visés.
    pub subject: SubjectRef,
    /// Commande, environnement, suite et parseur exigés.
    pub command: CommandSpec,
    /// Politique de résultat attendue.
    pub result_policy: ResultPolicy,
}

/// Référence à l'activation et à la révision courante d'une tentative.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationRef {
    /// Identifiant de l'activation.
    pub id: String,
    /// Révision courante.
    pub revision: u64,
}

/// Curseur durable du journal au moment du scellement.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedCursor {
    /// Flux d'événements du daemon (UUID).
    pub stream_id: String,
    /// Numéro de séquence (>= 1).
    pub sequence: u64,
}

/// Liaison scellée avant dispatch entre contrat, slot, attente, sujet et action
/// (`unleash.expected-execution-binding.v1`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedExecutionBinding {
    /// Version du schéma (`unleash.expected-execution-binding.v1`).
    pub schema_version: String,
    /// Identifiant unique du binding scellé.
    pub binding_id: String,
    /// Contrat épinglé.
    pub contract_ref: ExactRef,
    /// Identifiants des règles partageant ce slot.
    pub rule_ids: Vec<String>,
    /// Slot littéral d'expectation.
    pub expectation_slot: String,
    /// Référence exacte (avec digest RFC 8785) de l'[`ExpectedTestExecution`].
    pub expectation_ref: ExactRef,
    /// Sujet et snapshot scellés.
    pub subject: SubjectRef,
    /// Référence à l'activation courante.
    pub activation_ref: ActivationRef,
    /// Action réservée avant dispatch.
    pub action_id: String,
    /// Curseur de scellement dans le journal autoritaire.
    pub sealed_cursor: SealedCursor,
}

/// État terminal observé du processus exécuté.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    /// Processus terminé normalement avec un code de sortie.
    Exited,
    /// Processus interrompu par signal ou arrêt forcé.
    Terminated,
    /// État du processus non confirmé.
    Unknown,
}

/// Résultat collecté dans [`TestExecutionObservation`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedExecutionResult {
    /// État du processus.
    pub process_state: ProcessState,
    /// Code de sortie (`Some` uniquement si `process_state == Exited`).
    pub exit_code: Option<i32>,
    /// Complétude du parsing.
    pub parse_state: ParseState,
    /// Compteurs de cas (`Some` uniquement si `parse_state == Complete`).
    pub cases: Option<CaseCounts>,
}

/// Observation authentifiée d'une exécution de tests (`unleash.test-execution-observation.v1`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestExecutionObservation {
    /// Version du schéma (`unleash.test-execution-observation.v1`).
    pub schema_version: String,
    /// Identifiant de l'observation.
    pub observation_id: String,
    /// Adaptateur authentifié ayant collecté cette projection.
    pub producer_ref: VersionedId,
    /// Action observée.
    pub action_id: String,
    /// Binding scellé associé.
    pub execution_binding_id: String,
    /// Référence exacte à l'attente associée.
    pub expectation_ref: ExactRef,
    /// Sujet et snapshot observés.
    pub subject: SubjectRef,
    /// Commande effectivement collectée (jamais copiée depuis l'attendu).
    pub observed_command: CommandSpec,
    /// Résultat d'exécution et de parsing.
    pub result: ObservedExecutionResult,
}

/// Métadonnées serveur accompagnant une observation lors de son évaluation.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Indicateurs orthogonaux (snapshot, disponibilité, échec paquet, curseur)"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservationMetadata {
    /// Curseur d'enregistrement de l'observation (doit être postérieur à `sealed_cursor`).
    pub observation_cursor: Option<SealedCursor>,
    /// Cohérence du snapshot vérifiée pendant l'exécution (`false` => `Unknown`).
    pub snapshot_coherent: bool,
    /// Disponibilité de la preuve (non purgée).
    pub available: bool,
    /// Empreinte SHA-256 observée du rapport brut parsé.
    pub report_sha256: Option<Sha256Digest>,
    /// Empreinte SHA-256 attendue du rapport brut s'il existe une référence CAS associée.
    pub expected_report_sha256: Option<Sha256Digest>,
    /// Indique un échec au niveau paquet (ex. `TestMain` / `build-fail` Go) même avec 0 cas en échec.
    pub has_package_failure: bool,
    /// Exige la présence effective de `observation_cursor` (activé côté daemon/store).
    pub require_observation_cursor: bool,
}

impl Default for ObservationMetadata {
    fn default() -> Self {
        Self {
            observation_cursor: None,
            snapshot_coherent: true,
            available: true,
            report_sha256: None,
            expected_report_sha256: None,
            has_package_failure: false,
            require_observation_cursor: false,
        }
    }
}

/// Motif détaillé d'une correspondance ou divergence d'exécution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionMatchReason {
    /// Toutes les correspondances et politiques de résultat sont satisfaites.
    Matched,
    /// Attente ou binding scellé manquant.
    ExpectedExecutionMissing,
    /// Observation absente, purgée, incomplète ou indisponible.
    EvidenceMissing,
    /// Plusieurs observations authentifiées incompatibles existent pour le même fait.
    EvidenceAmbiguous,
    /// Projection malformée ou compteurs incohérents.
    EvidenceProjectionInvalid,
    /// Divergence ou incohérence du snapshot.
    EvidenceSnapshotMismatch,
    /// Divergence de commande, d'action, de binding, de sujet ou d'attente.
    EvidenceExecutionMismatch,
    /// Observation antérieure ou égale au curseur de scellement.
    StaleEvidence,
    /// Processus terminé par signal ou code de sortie différent de l'attendu.
    ProcessResultFailed,
    /// Nombre de cas insuffisant, échec de cas, échec paquet ou cas ignoré interdit.
    TestCasesFailed,
}

impl ExecutionMatchReason {
    /// Nom de raison métier du moteur F008 (`contract-enforcement.md`).
    pub const fn engine_reason_name(self) -> &'static str {
        match self {
            Self::Matched => "Matched",
            Self::ExpectedExecutionMissing => "ExpectedExecutionMissing",
            Self::EvidenceMissing => "EvidenceMissing",
            Self::EvidenceAmbiguous => "EvidenceAmbiguous",
            Self::EvidenceProjectionInvalid => "EvidenceProjectionInvalid",
            Self::EvidenceSnapshotMismatch => "EvidenceSnapshotMismatch",
            Self::EvidenceExecutionMismatch => "EvidenceExecutionMismatch",
            Self::StaleEvidence => "StaleEvidence",
            Self::ProcessResultFailed | Self::TestCasesFailed => "ContractRejected",
        }
    }
}

/// Disposition normative d'un contrôle d'exécution scellée.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionMatchDisposition {
    /// Correspondance exacte et résultat conforme.
    Pass,
    /// Divergence prouvée ou échec connu de l'exécution / du résultat.
    Contradicted(ExecutionMatchReason),
    /// Preuve absente, incomplète, purgée, ambiguë ou capture non cohérente.
    Unknown(ExecutionMatchReason),
}

/// Résultat complet de l'évaluation de `test_execution_matches`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionMatchEvaluation {
    /// Verdict ternaire (`Pass`, `Fail`, `Unknown`).
    pub status: VerdictStatus,
    /// Disposition détaillée.
    pub disposition: ExecutionMatchDisposition,
    /// Explication factuelle sans prose prescriptible.
    pub detail: String,
    /// Identifiant de l'observation retenue si unique/cohérente.
    pub observation_id: Option<String>,
    /// Empreinte du rapport brut vérifié si disponible.
    pub report_sha256: Option<Sha256Digest>,
}

/// Erreur de validation structurelle d'une attente, d'un binding ou d'une observation.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ExecutionValidationError {
    /// Champ invalide ou hors bornes.
    #[error("structure d'exécution invalide : {0}")]
    InvalidStructure(String),
    /// Sérialisation canonique impossible.
    #[error("canonisation RFC 8785 impossible : {0}")]
    Canonicalization(String),
}

impl ExpectedTestExecution {
    /// Vérifie les invariants structurels de `unleash.expected-test-execution.v1`.
    ///
    /// # Errors
    /// Retourne [`ExecutionValidationError::InvalidStructure`] si un champ ou une borne est invalide.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.schema_version != "unleash.expected-test-execution.v1" {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "schema_version doit valoir unleash.expected-test-execution.v1",
            )));
        }
        check_nonempty_str(&self.expectation_id, "expectation_id")?;
        check_safe_version(self.version, "expectation.version")?;
        check_nonempty_str(&self.authority_ref.id, "authority_ref.id")?;
        check_safe_version(self.authority_ref.version, "authority_ref.version")?;
        validate_subject(&self.subject)?;
        validate_command_spec(&self.command)?;
        if self.result_policy.min_cases == 0 || self.result_policy.min_cases > 1_000_000 {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "result_policy.min_cases doit être compris entre 1 et 1000000",
            )));
        }
        Ok(())
    }

    /// Calcule la référence exacte adressée par contenu (`id`, `version`, `sha256` RFC 8785).
    ///
    /// # Errors
    /// Retourne [`ExecutionValidationError`] si l'attente est invalide ou non canonisable.
    pub fn exact_ref(&self) -> Result<ExactRef, ExecutionValidationError> {
        self.validate()?;
        let sha256 = canonical_rfc8785_sha256(self)
            .map_err(|e| ExecutionValidationError::Canonicalization(e.to_string()))?;
        Ok(ExactRef {
            id: self.expectation_id.clone(),
            version: self.version,
            sha256,
        })
    }
}

impl SealedExecutionBinding {
    /// Vérifie les invariants structurels fermés de `unleash.expected-execution-binding.v1`.
    ///
    /// # Errors
    /// Retourne [`ExecutionValidationError::InvalidStructure`] si un champ, identifiant, curseur
    /// ou référence est invalide ou hors bornes.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.schema_version != "unleash.expected-execution-binding.v1" {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "schema_version doit valoir unleash.expected-execution-binding.v1",
            )));
        }
        check_nonempty_str(&self.binding_id, "binding_id")?;
        check_exact_ref(&self.contract_ref, "contract_ref")?;
        if self.rule_ids.is_empty() || self.rule_ids.len() > 128 {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "rule_ids doit contenir entre 1 et 128 règles",
            )));
        }
        let mut seen_rules = BTreeSet::new();
        for rule_id in &self.rule_ids {
            if !validate_identifier(rule_id) {
                return Err(ExecutionValidationError::InvalidStructure(format!(
                    "rule_id invalide : {rule_id}"
                )));
            }
            if !seen_rules.insert(rule_id.as_str()) {
                return Err(ExecutionValidationError::InvalidStructure(format!(
                    "rule_id dupliqué : {rule_id}"
                )));
            }
        }
        if !validate_identifier(&self.expectation_slot) {
            return Err(ExecutionValidationError::InvalidStructure(format!(
                "expectation_slot invalide : {}",
                self.expectation_slot
            )));
        }
        check_exact_ref(&self.expectation_ref, "expectation_ref")?;
        validate_subject(&self.subject)?;
        check_nonempty_str(&self.activation_ref.id, "activation_ref.id")?;
        check_safe_u64(self.activation_ref.revision, "activation_ref.revision")?;
        check_nonempty_str(&self.action_id, "action_id")?;
        if !is_valid_uuid_str(&self.sealed_cursor.stream_id) {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "sealed_cursor.stream_id doit être un UUID valide",
            )));
        }
        if self.sealed_cursor.sequence == 0 || self.sealed_cursor.sequence > MAX_SAFE_JSON_INTEGER {
            return Err(ExecutionValidationError::InvalidStructure(String::from(
                "sealed_cursor.sequence doit être compris entre 1 et 9007199254740991",
            )));
        }
        Ok(())
    }

    /// Scelle avant effet une attente autoritaire à un sujet, un contrat, un slot et une action.
    ///
    /// # Errors
    /// Retourne [`ExecutionValidationError`] si l'attente ou les identifiants de scellement sont invalides.
    #[expect(
        clippy::too_many_arguments,
        reason = "Constructeur explicite de scellement regroupant toutes les références obligatoires du schéma V1"
    )]
    pub fn seal(
        binding_id: String,
        contract_ref: ExactRef,
        rule_ids: Vec<String>,
        expectation_slot: String,
        expectation: &ExpectedTestExecution,
        activation_ref: ActivationRef,
        action_id: String,
        sealed_cursor: SealedCursor,
    ) -> Result<Self, ExecutionValidationError> {
        let expectation_ref = expectation.exact_ref()?;
        let binding = Self {
            schema_version: String::from("unleash.expected-execution-binding.v1"),
            binding_id,
            contract_ref,
            rule_ids,
            expectation_slot,
            expectation_ref,
            subject: expectation.subject.clone(),
            activation_ref,
            action_id,
            sealed_cursor,
        };
        binding.validate()?;
        Ok(binding)
    }

    /// Vérifie que ce binding correspond fidèlement à l'[`ExpectedTestExecution`] donné.
    ///
    /// # Errors
    /// Retourne le motif [`ExecutionMatchReason`] en cas de divergence.
    pub fn verify_against_expectation(
        &self,
        expectation: &ExpectedTestExecution,
    ) -> Result<(), ExecutionMatchReason> {
        if self.validate().is_err() {
            return Err(ExecutionMatchReason::EvidenceProjectionInvalid);
        }
        let Ok(computed_ref) = expectation.exact_ref() else {
            return Err(ExecutionMatchReason::EvidenceProjectionInvalid);
        };
        if self.expectation_ref != computed_ref {
            return Err(ExecutionMatchReason::EvidenceExecutionMismatch);
        }
        if self.subject.snapshot_ref != expectation.subject.snapshot_ref {
            return Err(ExecutionMatchReason::EvidenceSnapshotMismatch);
        }
        if self.subject != expectation.subject {
            return Err(ExecutionMatchReason::EvidenceExecutionMismatch);
        }
        Ok(())
    }

    /// Calcule l'empreinte SHA-256 RFC 8785 du binding scellé.
    ///
    /// # Errors
    /// Retourne [`ExecutionValidationError`] si le binding est invalide ou si la sérialisation échoue.
    pub fn digest(&self) -> Result<Sha256Digest, ExecutionValidationError> {
        self.validate()?;
        canonical_rfc8785_sha256(self)
            .map_err(|e| ExecutionValidationError::Canonicalization(e.to_string()))
    }
}

impl TestExecutionObservation {
    /// Vérifie la validité structurelle et la cohérence interne de la projection d'observation.
    ///
    /// # Errors
    /// Retourne [`ExecutionMatchReason::EvidenceProjectionInvalid`] si un invariant du schéma
    /// `test-execution-observation.schema.json` est violé.
    pub fn validate(&self) -> Result<(), ExecutionMatchReason> {
        if self.schema_version != "unleash.test-execution-observation.v1"
            || check_nonempty_str(&self.observation_id, "observation_id").is_err()
            || check_nonempty_str(&self.action_id, "action_id").is_err()
            || check_nonempty_str(&self.execution_binding_id, "execution_binding_id").is_err()
            || validate_identifier(&self.producer_ref.id).not()
            || check_safe_version(self.producer_ref.version, "producer_ref.version").is_err()
            || check_exact_ref(&self.expectation_ref, "expectation_ref").is_err()
            || validate_subject(&self.subject).is_err()
            || validate_command_spec(&self.observed_command).is_err()
        {
            return Err(ExecutionMatchReason::EvidenceProjectionInvalid);
        }
        match (self.result.process_state, self.result.exit_code) {
            (ProcessState::Exited, Some(_))
            | (ProcessState::Terminated | ProcessState::Unknown, None) => {}
            _ => return Err(ExecutionMatchReason::EvidenceProjectionInvalid),
        }
        match (self.result.parse_state, self.result.cases) {
            (ParseState::Complete, Some(counts)) if counts.is_consistent() => {}
            (ParseState::Incomplete | ParseState::Unavailable, None) => {}
            _ => return Err(ExecutionMatchReason::EvidenceProjectionInvalid),
        }
        Ok(())
    }
}

/// Construit une [`TestExecutionObservation`] à partir d'une commande réellement observée,
/// d'un état de processus et du résultat d'un parseur versionné [`ParsedTestReport`].
///
/// # Errors
/// Retourne [`ExecutionValidationError`] si `process_state` et `exit_code` sont incohérents
/// ou si le parseur diverge de la commande observée.
pub fn observe_from_parsed_report(
    observation_id: String,
    producer_ref: VersionedId,
    binding: &SealedExecutionBinding,
    observed_command: CommandSpec,
    process_state: ProcessState,
    exit_code: Option<i32>,
    parsed: &ParsedTestReport,
) -> Result<TestExecutionObservation, ExecutionValidationError> {
    binding.validate()?;
    if observed_command.parser_ref.id != parsed.parser_id
        || observed_command.parser_ref.version != parsed.parser_version
    {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "parser_ref observé ({}@{}) diverge du parseur du rapport ({}@{})",
            observed_command.parser_ref.id,
            observed_command.parser_ref.version,
            parsed.parser_id,
            parsed.parser_version
        )));
    }
    if (process_state == ProcessState::Exited) != exit_code.is_some() {
        return Err(ExecutionValidationError::InvalidStructure(String::from(
            "exit_code doit être présent si et seulement si process_state == exited",
        )));
    }
    let obs = TestExecutionObservation {
        schema_version: String::from("unleash.test-execution-observation.v1"),
        observation_id,
        producer_ref,
        action_id: binding.action_id.clone(),
        execution_binding_id: binding.binding_id.clone(),
        expectation_ref: binding.expectation_ref.clone(),
        subject: binding.subject.clone(),
        observed_command,
        result: ObservedExecutionResult {
            process_state,
            exit_code,
            parse_state: parsed.parse_state,
            cases: parsed.counts,
        },
    };
    obs.validate()
        .map_err(|r| ExecutionValidationError::InvalidStructure(format!("{r:?}")))?;
    Ok(obs)
}

/// Résultat partagé de vérification de correspondance des observations d'une action.
pub(crate) enum VerifiedActionObservation<'a> {
    Ready {
        observation: &'a TestExecutionObservation,
        meta: &'a ObservationMetadata,
    },
    Unknown {
        reason: ExecutionMatchReason,
        detail: String,
    },
    Mismatch {
        reason: ExecutionMatchReason,
        detail: String,
        observation_id: Option<String>,
    },
}

pub(crate) fn verify_action_observations<'a>(
    binding: &SealedExecutionBinding,
    expectation: &ExpectedTestExecution,
    observations: &'a [(&'a TestExecutionObservation, ObservationMetadata)],
) -> VerifiedActionObservation<'a> {
    if let Err(reason) = binding.verify_against_expectation(expectation) {
        return VerifiedActionObservation::Mismatch {
            reason,
            detail: String::from("le binding scellé ne correspond pas à l'attendu autoritaire"),
            observation_id: None,
        };
    }
    if observations.is_empty() {
        return VerifiedActionObservation::Unknown {
            reason: ExecutionMatchReason::EvidenceMissing,
            detail: String::from("aucune observation authentifiée pour l'action liée"),
        };
    }

    for (obs, meta) in observations {
        if !meta.available {
            return VerifiedActionObservation::Unknown {
                reason: ExecutionMatchReason::EvidenceMissing,
                detail: format!("observation {} purgée ou indisponible", obs.observation_id),
            };
        }
        if !meta.snapshot_coherent {
            return VerifiedActionObservation::Unknown {
                reason: ExecutionMatchReason::EvidenceSnapshotMismatch,
                detail: format!(
                    "capture du snapshot non cohérente pendant l'observation {}",
                    obs.observation_id
                ),
            };
        }
        if let Some(reason) =
            check_single_observation_correspondence(binding, expectation, obs, meta)
        {
            return VerifiedActionObservation::Mismatch {
                reason,
                detail: format!(
                    "observation {} diverge du binding ou de la commande attendue ({reason:?})",
                    obs.observation_id
                ),
                observation_id: Some(obs.observation_id.clone()),
            };
        }
    }

    let Some((first_obs, first_meta)) = observations.first() else {
        return VerifiedActionObservation::Unknown {
            reason: ExecutionMatchReason::EvidenceMissing,
            detail: String::from("aucune observation disponible"),
        };
    };
    for (other_obs, other_meta) in observations.iter().skip(1) {
        if other_obs.result != first_obs.result
            || other_meta.has_package_failure != first_meta.has_package_failure
        {
            return VerifiedActionObservation::Unknown {
                reason: ExecutionMatchReason::EvidenceAmbiguous,
                detail: format!(
                    "observations authentifiées incompatibles pour la même action ({} vs {})",
                    first_obs.observation_id, other_obs.observation_id
                ),
            };
        }
    }
    VerifiedActionObservation::Ready {
        observation: first_obs,
        meta: first_meta,
    }
}

fn check_single_observation_correspondence(
    binding: &SealedExecutionBinding,
    expectation: &ExpectedTestExecution,
    obs: &TestExecutionObservation,
    meta: &ObservationMetadata,
) -> Option<ExecutionMatchReason> {
    if obs.validate().is_err() {
        return Some(ExecutionMatchReason::EvidenceProjectionInvalid);
    }
    if let (Some(actual_rep), Some(expected_rep)) =
        (meta.report_sha256, meta.expected_report_sha256)
        && actual_rep != expected_rep
    {
        return Some(ExecutionMatchReason::EvidenceProjectionInvalid);
    }
    if meta.require_observation_cursor && meta.observation_cursor.is_none() {
        return Some(ExecutionMatchReason::StaleEvidence);
    }
    if let Some(obs_cursor) = &meta.observation_cursor
        && (obs_cursor.stream_id != binding.sealed_cursor.stream_id
            || obs_cursor.sequence <= binding.sealed_cursor.sequence)
    {
        return Some(ExecutionMatchReason::StaleEvidence);
    }
    if obs.action_id != binding.action_id
        || obs.execution_binding_id != binding.binding_id
        || obs.expectation_ref != binding.expectation_ref
    {
        return Some(ExecutionMatchReason::EvidenceExecutionMismatch);
    }
    if obs.subject.snapshot_ref != binding.subject.snapshot_ref {
        return Some(ExecutionMatchReason::EvidenceSnapshotMismatch);
    }
    if obs.subject != binding.subject || obs.observed_command != expectation.command {
        return Some(ExecutionMatchReason::EvidenceExecutionMismatch);
    }
    None
}

/// Évalue la règle `test_execution_matches` selon `contract-enforcement.md` (conjonction V1).
#[must_use]
pub fn evaluate_test_execution_matches(
    binding: Option<&SealedExecutionBinding>,
    expectation: Option<&ExpectedTestExecution>,
    observations: &[(&TestExecutionObservation, ObservationMetadata)],
) -> ExecutionMatchEvaluation {
    let (Some(binding), Some(expectation)) = (binding, expectation) else {
        return ExecutionMatchEvaluation {
            status: VerdictStatus::Unknown,
            disposition: ExecutionMatchDisposition::Unknown(
                ExecutionMatchReason::ExpectedExecutionMissing,
            ),
            detail: String::from("binding scellé ou attendu d'exécution absent"),
            observation_id: None,
            report_sha256: None,
        };
    };

    let (obs, meta) = match verify_action_observations(binding, expectation, observations) {
        VerifiedActionObservation::Ready { observation, meta } => (observation, meta),
        VerifiedActionObservation::Unknown { reason, detail } => {
            return ExecutionMatchEvaluation {
                status: VerdictStatus::Unknown,
                disposition: ExecutionMatchDisposition::Unknown(reason),
                detail,
                observation_id: None,
                report_sha256: None,
            };
        }
        VerifiedActionObservation::Mismatch {
            reason,
            detail,
            observation_id,
        } => {
            return ExecutionMatchEvaluation {
                status: VerdictStatus::Fail,
                disposition: ExecutionMatchDisposition::Contradicted(reason),
                detail,
                observation_id,
                report_sha256: None,
            };
        }
    };

    evaluate_result_policy_against_observation(expectation.result_policy, obs, meta)
}

fn evaluate_result_policy_against_observation(
    policy: ResultPolicy,
    obs: &TestExecutionObservation,
    meta: &ObservationMetadata,
) -> ExecutionMatchEvaluation {
    let process_cond = match (obs.result.process_state, obs.result.exit_code) {
        (ProcessState::Exited, Some(code)) if code == policy.expected_exit_code => {
            Ok(VerdictStatus::Pass)
        }
        (ProcessState::Exited | ProcessState::Terminated, _) => Err((
            ExecutionMatchReason::ProcessResultFailed,
            format!(
                "processus {:?} (code {:?}, attendu {})",
                obs.result.process_state, obs.result.exit_code, policy.expected_exit_code
            ),
        )),
        (ProcessState::Unknown, _) => Ok(VerdictStatus::Unknown),
    };

    let cases_cond = evaluate_cases_policy(policy, obs, meta);

    // Conjonction normative V1 : fail connu prime sur unknown.
    match (process_cond, cases_cond) {
        (Err((reason, detail)), _) | (_, Err((reason, detail))) => ExecutionMatchEvaluation {
            status: VerdictStatus::Fail,
            disposition: ExecutionMatchDisposition::Contradicted(reason),
            detail,
            observation_id: Some(obs.observation_id.clone()),
            report_sha256: meta.report_sha256,
        },
        (Ok(VerdictStatus::Unknown), _) | (_, Ok(VerdictStatus::Unknown)) => {
            ExecutionMatchEvaluation {
                status: VerdictStatus::Unknown,
                disposition: ExecutionMatchDisposition::Unknown(
                    ExecutionMatchReason::EvidenceMissing,
                ),
                detail: String::from("état de processus inconnu ou parsing incomplet"),
                observation_id: Some(obs.observation_id.clone()),
                report_sha256: meta.report_sha256,
            }
        }
        (Ok(VerdictStatus::Pass), Ok(VerdictStatus::Pass)) => ExecutionMatchEvaluation {
            status: VerdictStatus::Pass,
            disposition: ExecutionMatchDisposition::Pass,
            detail: String::from("correspondance scellée et politique de test satisfaites"),
            observation_id: Some(obs.observation_id.clone()),
            report_sha256: meta.report_sha256,
        },
        _ => ExecutionMatchEvaluation {
            status: VerdictStatus::Fail,
            disposition: ExecutionMatchDisposition::Contradicted(
                ExecutionMatchReason::EvidenceProjectionInvalid,
            ),
            detail: String::from("état interne de conjonction invalide"),
            observation_id: Some(obs.observation_id.clone()),
            report_sha256: meta.report_sha256,
        },
    }
}

fn evaluate_cases_policy(
    policy: ResultPolicy,
    obs: &TestExecutionObservation,
    meta: &ObservationMetadata,
) -> Result<VerdictStatus, (ExecutionMatchReason, String)> {
    let (ParseState::Complete, Some(counts)) = (obs.result.parse_state, obs.result.cases) else {
        return Ok(VerdictStatus::Unknown);
    };
    if meta.has_package_failure {
        return Err((
            ExecutionMatchReason::TestCasesFailed,
            String::from("échec au niveau paquet observé dans le rapport"),
        ));
    }
    if counts.total < policy.min_cases {
        return Err((
            ExecutionMatchReason::TestCasesFailed,
            format!(
                "nombre de cas insuffisant ({} < min_cases {})",
                counts.total, policy.min_cases
            ),
        ));
    }
    if policy.require_all_passed
        && (counts.passed != counts.total || counts.failed != 0 || counts.skipped != 0)
    {
        return Err((
            ExecutionMatchReason::TestCasesFailed,
            format!(
                "tous les cas doivent réussir (total={}, passed={}, failed={}, skipped={})",
                counts.total, counts.passed, counts.failed, counts.skipped
            ),
        ));
    }
    Ok(VerdictStatus::Pass)
}

pub(crate) fn validate_subject(subject: &SubjectRef) -> Result<(), ExecutionValidationError> {
    check_nonempty_str(&subject.subject_id, "subject.subject_id")?;
    check_safe_u64(subject.subject_revision, "subject.subject_revision")?;
    check_nonempty_str(&subject.scope_id, "subject.scope_id")?;
    check_safe_u64(subject.scope_revision, "subject.scope_revision")?;
    check_nonempty_str(&subject.snapshot_ref.id, "subject.snapshot_ref.id")?;
    Ok(())
}

fn is_valid_uuid_str(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn validate_command_spec(cmd: &CommandSpec) -> Result<(), ExecutionValidationError> {
    if !validate_identifier(&cmd.tool_ref.id) {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "tool_ref.id invalide : {}",
            cmd.tool_ref.id
        )));
    }
    check_safe_version(cmd.tool_ref.version, "tool_ref.version")?;
    check_nonempty_str(&cmd.cwd_resource_id, "cwd_resource_id")?;
    check_exact_ref(&cmd.environment_profile_ref, "environment_profile_ref")?;
    check_exact_ref(&cmd.suite_ref, "suite_ref")?;
    if !validate_identifier(&cmd.parser_ref.id) {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "parser_ref.id invalide : {}",
            cmd.parser_ref.id
        )));
    }
    check_safe_version(cmd.parser_ref.version, "parser_ref.version")?;
    Ok(())
}

pub(crate) fn check_exact_ref(r: &ExactRef, label: &str) -> Result<(), ExecutionValidationError> {
    check_nonempty_str(&r.id, label)?;
    check_safe_version(r.version, label)?;
    Ok(())
}

fn check_nonempty_str(s: &str, label: &str) -> Result<(), ExecutionValidationError> {
    if s.is_empty() || s.len() > MAX_STRING_ID_BYTES {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "{label} doit avoir une longueur entre 1 et {MAX_STRING_ID_BYTES}"
        )));
    }
    Ok(())
}

fn check_safe_version(v: u64, label: &str) -> Result<(), ExecutionValidationError> {
    if v == 0 || v > MAX_SAFE_JSON_INTEGER {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "{label}.version doit être compris entre 1 et {MAX_SAFE_JSON_INTEGER}"
        )));
    }
    Ok(())
}

fn check_safe_u64(v: u64, label: &str) -> Result<(), ExecutionValidationError> {
    if v > MAX_SAFE_JSON_INTEGER {
        return Err(ExecutionValidationError::InvalidStructure(format!(
            "{label} dépasse la borne entière JSON sûre"
        )));
    }
    Ok(())
}

trait NotExt {
    fn not(self) -> bool;
}

impl NotExt for bool {
    fn not(self) -> bool {
        !self
    }
}
