// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-C1 — validation d'une définition de profil de contrat et de règles
//! (limites 1 Mio, profondeur 64, 128 règles, catalogue allowlisté v1/v2, digeste RFC 8785).

use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, Write};

use serde::Serialize;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use thiserror::Error;
use unleash_domain::Sha256Digest;

use super::verdict::{OnUnknown, RuleSeverity};

/// Taille maximale d'un document de contrat ou profil évalué (1 Mio).
pub const MAX_CONTRACT_BYTES: usize = 1024 * 1024;
/// Profondeur JSON maximale autorisée pour les contrats, profils et instances (64 niveaux).
pub const MAX_CONTRACT_JSON_DEPTH: usize = 64;
/// Nombre maximal de règles par contrat (128).
pub const MAX_CONTRACT_RULES: usize = 128;
/// Longueur maximale d'un pointeur JSON dans les paramètres d'une règle (1024 octets).
pub const MAX_POINTER_BYTES: usize = 1024;
/// Longueur maximale d'un identifiant canonique de règle, slot ou profil (128 octets).
pub const MAX_IDENTIFIER_BYTES: usize = 128;
/// Borne maximale d'un entier sûr JavaScript / JSON (`2^53 - 1`).
const MAX_SAFE_JSON_INTEGER: u64 = 9_007_199_254_740_991;

/// Version épinglée du catalogue de validateurs du moteur de contrats.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ValidatorCatalogVersion {
    /// Catalogue historique V1 (11 validateurs).
    V1 = 1,
    /// Catalogue V2 livré en V1 R7 (13 validateurs dont `test_execution_matches` et `claim_predicate_matches`).
    V2 = 2,
}

impl ValidatorCatalogVersion {
    /// Construit la version du catalogue à partir de son numéro entier.
    ///
    /// # Errors
    /// Retourne [`ContractDefinitionError::InvalidContractProfile`] si la version est inconnue.
    pub fn from_u64(version: u64) -> Result<Self, ContractDefinitionError> {
        match version {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            _ => Err(ContractDefinitionError::InvalidContractProfile(format!(
                "version de validator-catalog inconnue : {version}"
            ))),
        }
    }
}

/// Catalogue fermé des validateurs autorisés (F008 / ADR-07 R7).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ValidatorKind {
    /// Validation JSON Schema Draft 2020-12 hors ligne.
    JsonSchema,
    /// Présence d'un artefact produit.
    ArtifactPresent,
    /// Intégrité d'un artefact par empreinte attendue.
    ArtifactDigest,
    /// Ressource dans le périmètre de scope.
    PathWithinScope,
    /// Identité de snapshot Git cohérente.
    GitSnapshotMatches,
    /// Code de sortie d'un processus observé.
    ObservedProcessExit,
    /// Résultat d'une observation de tests parsée (catalogue historique).
    TestObservationMatches,
    /// Intégrité structurelle des liens d'un claim (jamais preuve de vérité).
    ClaimEvidenceLinks,
    /// Diff Git dans le périmètre autorisé.
    DiffWithinScope,
    /// Intégration Git observée sur la cible.
    IntegrationObserved,
    /// Reçu de découverte préalable présent et cohérent.
    DiscoveryReceiptPresent,
    /// Correspondance stricte d'une exécution de test contre son attendu scellé (V2).
    TestExecutionMatches,
    /// Vérité observable d'un prédicat fermé de claim contre observations autorisées (V2).
    ClaimPredicateMatches,
}

impl ValidatorKind {
    /// Parse le nom canonique du validateur pour la version du catalogue épinglée.
    ///
    /// # Errors
    /// Retourne [`ContractDefinitionError::UnknownValidator`] si le nom est inconnu ou indisponible
    /// dans la version du catalogue demandée.
    pub fn parse_for_catalog(
        name: &str,
        catalog: ValidatorCatalogVersion,
    ) -> Result<Self, ContractDefinitionError> {
        let kind = match name {
            "json_schema" => Self::JsonSchema,
            "artifact_present" => Self::ArtifactPresent,
            "artifact_digest" => Self::ArtifactDigest,
            "path_within_scope" => Self::PathWithinScope,
            "git_snapshot_matches" => Self::GitSnapshotMatches,
            "observed_process_exit" => Self::ObservedProcessExit,
            "test_observation_matches" => Self::TestObservationMatches,
            "claim_evidence_links" => Self::ClaimEvidenceLinks,
            "diff_within_scope" => Self::DiffWithinScope,
            "integration_observed" => Self::IntegrationObserved,
            "discovery_receipt_present" => Self::DiscoveryReceiptPresent,
            "test_execution_matches" => Self::TestExecutionMatches,
            "claim_predicate_matches" => Self::ClaimPredicateMatches,
            _ => return Err(ContractDefinitionError::UnknownValidator(name.to_owned())),
        };
        if kind.min_catalog_version() > catalog {
            return Err(ContractDefinitionError::UnknownValidator(format!(
                "{name} requiert validator-catalog v2"
            )));
        }
        Ok(kind)
    }

    /// Nom canonique sur le fil.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JsonSchema => "json_schema",
            Self::ArtifactPresent => "artifact_present",
            Self::ArtifactDigest => "artifact_digest",
            Self::PathWithinScope => "path_within_scope",
            Self::GitSnapshotMatches => "git_snapshot_matches",
            Self::ObservedProcessExit => "observed_process_exit",
            Self::TestObservationMatches => "test_observation_matches",
            Self::ClaimEvidenceLinks => "claim_evidence_links",
            Self::DiffWithinScope => "diff_within_scope",
            Self::IntegrationObserved => "integration_observed",
            Self::DiscoveryReceiptPresent => "discovery_receipt_present",
            Self::TestExecutionMatches => "test_execution_matches",
            Self::ClaimPredicateMatches => "claim_predicate_matches",
        }
    }

    /// Version minimale de `validator-catalog` requise par ce validateur.
    pub const fn min_catalog_version(self) -> ValidatorCatalogVersion {
        match self {
            Self::TestExecutionMatches | Self::ClaimPredicateMatches => ValidatorCatalogVersion::V2,
            _ => ValidatorCatalogVersion::V1,
        }
    }
}

/// Phase d'application d'une règle contractuelle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RulePhase {
    /// Validation d'entrée.
    Input,
    /// Contrôle préalable à un effet externe.
    PreAction,
    /// Observation immédiate post-action.
    PostAction,
    /// Évaluation à la clôture.
    Completion,
}

impl RulePhase {
    /// Parse le nom canonique d'une phase.
    ///
    /// # Errors
    /// Retourne [`ContractDefinitionError::InvalidRuleParameters`] si la phase est inconnue.
    pub fn parse(raw: &str) -> Result<Self, ContractDefinitionError> {
        match raw {
            "input" => Ok(Self::Input),
            "pre_action" => Ok(Self::PreAction),
            "post_action" => Ok(Self::PostAction),
            "completion" => Ok(Self::Completion),
            _ => Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "phase contractuelle invalide : {raw}"
            ))),
        }
    }

    /// Nom canonique de la phase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::PreAction => "pre_action",
            Self::PostAction => "post_action",
            Self::Completion => "completion",
        }
    }
}

/// Cible d'un contrôle `json_schema`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaTarget {
    /// Entrées de tâche/skill.
    Input,
    /// Sortie candidate.
    Output,
}

/// Prédicats observables fermés V1 pour les claims (`contract-claim.schema.json`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosedPredicateId {
    /// Code de sortie entier signé (`i32`) d'un processus `exited`.
    ProcessExitCode,
    /// Satisfaction booléenne d'une attente de test liée.
    TestExpectationSatisfied,
}

impl ClosedPredicateId {
    /// Nom canonique du prédicat.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProcessExitCode => "process.exit_code",
            Self::TestExpectationSatisfied => "test.expectation_satisfied",
        }
    }
}

/// Référence fermée et versionnée à un prédicat de claim V1.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PredicateRef {
    /// Identifiant du prédicat fermé.
    pub id: ClosedPredicateId,
    /// Numéro de version exact (`1` en V1).
    pub version: u32,
}

impl PredicateRef {
    /// Parse un couple `(id, version)` selon le catalogue fermé V1.
    ///
    /// # Errors
    /// Retourne [`ContractDefinitionError::UnknownClaimPredicate`] pour tout autre nom ou version.
    pub fn parse(id: &str, version: u64) -> Result<Self, ContractDefinitionError> {
        match (id, version) {
            ("process.exit_code", 1) => Ok(Self {
                id: ClosedPredicateId::ProcessExitCode,
                version: 1,
            }),
            ("test.expectation_satisfied", 1) => Ok(Self {
                id: ClosedPredicateId::TestExpectationSatisfied,
                version: 1,
            }),
            _ => Err(ContractDefinitionError::UnknownClaimPredicate {
                id: id.to_owned(),
                version,
            }),
        }
    }
}

/// Paramètres typés et validés d'une règle contractuelle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleParameters {
    /// `json_schema` : `{ target: "input" | "output" }`.
    JsonSchema {
        /// Cible du contrôle de forme.
        target: SchemaTarget,
    },
    /// `artifact_present`.
    ArtifactPresent {
        /// Pointeur vers l'artefact produit.
        output_pointer: String,
    },
    /// `artifact_digest`.
    ArtifactDigest {
        /// Pointeur vers l'artefact produit.
        output_pointer: String,
        /// Pointeur vers le digest attendu (`/input` ou `/context`).
        expected_digest_pointer: String,
    },
    /// `path_within_scope`.
    PathWithinScope {
        /// Pointeur vers les identités de ressources.
        resource_pointer: String,
    },
    /// `git_snapshot_matches`.
    GitSnapshotMatches {
        /// Pointeur vers l'observation.
        evidence_pointer: String,
        /// Pointeur vers le snapshot attendu (`/input` ou `/context`).
        expected_snapshot_pointer: String,
    },
    /// `observed_process_exit`.
    ObservedProcessExit {
        /// Pointeur vers l'observation de processus.
        observation_pointer: String,
        /// Code de sortie attendu.
        expected_exit_code: i32,
    },
    /// `test_observation_matches`.
    TestObservationMatches {
        /// Pointeur vers l'observation de tests.
        observation_pointer: String,
        /// Pointeur vers le snapshot attendu (`/input` ou `/context`).
        expected_snapshot_pointer: String,
        /// Identifiant du parseur.
        parser_id: String,
        /// Version du parseur.
        parser_version: u64,
        /// Nombre minimal de cas exigés.
        min_cases: u32,
        /// Exige zéro échec et zéro cas ignoré.
        require_all_passed: bool,
    },
    /// `claim_evidence_links`.
    ClaimEvidenceLinks {
        /// Pointeur vers le claim.
        claim_pointer: String,
        /// Vérifier la correspondance de snapshot.
        require_snapshot_match: bool,
    },
    /// `diff_within_scope`.
    DiffWithinScope {
        /// Pointeur vers le diff contrôlé.
        diff_pointer: String,
    },
    /// `integration_observed`.
    IntegrationObserved {
        /// Pointeur vers l'observation d'intégration.
        observation_pointer: String,
        /// Pointeur vers la référence cible (`/input` ou `/context`).
        target_ref_pointer: String,
        /// Pointeur vers les commits attendus (`/input` ou `/context`).
        expected_commits_pointer: String,
    },
    /// `discovery_receipt_present`.
    DiscoveryReceiptPresent {
        /// Catégories de ressources couvertes.
        resource_kinds: Vec<String>,
        /// Exige un événement préalable à la création.
        require_prior_event: bool,
        /// Exige une décision explicite reuse/create.
        require_decision: bool,
    },
    /// `test_execution_matches` (V2).
    TestExecutionMatches {
        /// Pointeur vers l'observation de test.
        observation_pointer: String,
        /// Nom littéral du slot d'attendu scellé.
        expectation_slot: String,
    },
    /// `claim_predicate_matches` (V2).
    ClaimPredicateMatches {
        /// Pointeur vers le claim typé.
        claim_pointer: String,
        /// Nom littéral du slot d'attendu scellé.
        expectation_slot: String,
        /// Référence fermée au prédicat V1 vérifié.
        predicate_ref: PredicateRef,
    },
}

/// Règle contractuelle validée avec ses paramètres typés et son empreinte RFC 8785.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedContractRule {
    /// Identifiant unique de la règle dans son contrat.
    pub id: String,
    /// Validateur catalogué.
    pub validator: ValidatorKind,
    /// Phase d'exécution.
    pub phase: RulePhase,
    /// Sévérité (`required` ou `informational`).
    pub severity: RuleSeverity,
    /// Politique de clôture sur `Unknown`.
    pub on_unknown: OnUnknown,
    /// Paramètres validés.
    pub parameters: RuleParameters,
    /// Objet JSON brut canonisé.
    pub raw: Value,
    /// Empreinte SHA-256 RFC 8785 de la règle.
    pub digest: Sha256Digest,
}

/// Définition complète et validée d'un contrat (`skill.contract`).
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedContractDefinition {
    /// Identifiant du contrat.
    pub contract_id: String,
    /// Version du contrat.
    pub version: u64,
    /// Règles validées (1..=128).
    pub rules: Vec<ValidatedContractRule>,
    /// Slots d'attendu dérivés (`test_execution_matches`, `claim_predicate_matches`), triés sans doublon.
    pub required_expectation_slots: Vec<String>,
    /// Version minimale de `validator-catalog` requise par les règles.
    pub required_catalog_version: ValidatorCatalogVersion,
    /// Empreinte SHA-256 RFC 8785 du document de contrat.
    pub digest: Sha256Digest,
}

/// Référence versionnée d'un composant d'exécution (`compiler`, `evaluator`, `validator_catalog`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionedComponentRef {
    /// Identifiant canonique du composant.
    pub id: String,
    /// Numéro de version entier (>= 1).
    pub version: u64,
}

/// Versions d'exécution épinglées dans un `unleash.contract-profile.v1`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionVersionsPin {
    /// Compilateur de workflow épinglé.
    pub compiler: VersionedComponentRef,
    /// Évaluateur de contrat épinglé.
    pub evaluator: VersionedComponentRef,
    /// Catalogue de validateurs épinglé.
    pub validator_catalog: VersionedComponentRef,
}

/// Empreinte attendue d'une règle obligatoire dans un profil contractuel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequiredRuleDigest {
    /// Identifiant de la règle obligatoire.
    pub id: String,
    /// Empreinte SHA-256 RFC 8785 attendue.
    pub sha256: Sha256Digest,
}

/// Profil contractuel fermé validé (`unleash.contract-profile.v1`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedContractProfile {
    /// Identifiant du profil.
    pub profile_id: String,
    /// Version du profil.
    pub version: u64,
    /// Empreinte attendue de `input_schema`.
    pub input_schema_sha256: Sha256Digest,
    /// Empreinte attendue de `output_schema`.
    pub output_schema_sha256: Sha256Digest,
    /// Liste des règles obligatoires et de leurs empreintes exactes (1..=128).
    pub required_rules: Vec<RequiredRuleDigest>,
    /// Validateurs autorisés en extension conjonctive.
    pub allowed_extension_validators: Vec<ValidatorKind>,
    /// Versions épinglées (compilateur, évaluateur, catalogue).
    pub execution_versions: ExecutionVersionsPin,
    /// Empreinte SHA-256 RFC 8785 du profil complet.
    pub digest: Sha256Digest,
}

/// Erreur de validation d'une définition de contrat ou d'un profil.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ContractDefinitionError {
    /// Dépassement de taille (> 1 Mio), profondeur (> 64) ou nombre de règles (> 128).
    #[error("limite de contrat dépassée : {0}")]
    SchemaLimitExceeded(&'static str),
    /// Validateur absent du catalogue épinglé.
    #[error("validateur inconnu ou indisponible dans le catalogue : {0}")]
    UnknownValidator(String),
    /// Prédicat de claim inconnu ou version non prise en charge.
    #[error("prédicat de claim inconnu : {id}@{version}")]
    UnknownClaimPredicate {
        /// Nom du prédicat demandé.
        id: String,
        /// Version demandée.
        version: u64,
    },
    /// Paramètres, pointeur JSON ou phase de règle invalides.
    #[error("paramètres de règle contractuelle invalides : {0}")]
    InvalidRuleParameters(String),
    /// Structure ou contraintes du profil contractuel invalides.
    #[error("profil contractuel invalide : {0}")]
    InvalidContractProfile(String),
    /// JSON syntaxiquement invalide ou non UTF-8.
    #[error("document JSON de contrat invalide : {0}")]
    InvalidJson(String),
}

/// Calcule le digest SHA-256 des octets canoniques RFC 8785 (JCS) d'une valeur sérialisable.
///
/// # Errors
/// Retourne [`ContractDefinitionError::InvalidJson`] si la sérialisation JCS échoue.
pub fn canonical_rfc8785_sha256<T: Serialize>(
    value: &T,
) -> Result<Sha256Digest, ContractDefinitionError> {
    let bytes = serde_jcs::to_vec(value)
        .map_err(|err| ContractDefinitionError::InvalidJson(err.to_string()))?;
    Ok(Sha256Digest::from_bytes(&bytes))
}

/// Vérifie la taille (<= 1 Mio), l'UTF-8 et la profondeur d'imbrication JSON (<= 64) avant décodage.
///
/// # Errors
/// Retourne [`ContractDefinitionError::SchemaLimitExceeded`] en cas de dépassement, ou
/// [`ContractDefinitionError::InvalidJson`] si les octets ne sont pas de l'UTF-8 valide.
pub fn check_json_bounds_bytes(
    bytes: &[u8],
    max_bytes: usize,
    max_depth: usize,
) -> Result<(), ContractDefinitionError> {
    if bytes.len() > max_bytes {
        return Err(ContractDefinitionError::SchemaLimitExceeded(
            "taille maximale du document JSON dépassée (1 Mio)",
        ));
    }
    if std::str::from_utf8(bytes).is_err() {
        return Err(ContractDefinitionError::InvalidJson(String::from(
            "document non UTF-8",
        )));
    }
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err(ContractDefinitionError::SchemaLimitExceeded(
                        "profondeur JSON maximale dépassée (64 niveaux)",
                    ));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Vérifie la profondeur (<= 64) et la taille sérialisée (<= 1 Mio) d'une `serde_json::Value`.
///
/// # Errors
/// Retourne [`ContractDefinitionError::SchemaLimitExceeded`] si une borne est dépassée.
pub fn check_json_bounds_value(value: &Value) -> Result<(), ContractDefinitionError> {
    if !within_json_depth(value, 0) {
        return Err(ContractDefinitionError::SchemaLimitExceeded(
            "profondeur JSON maximale dépassée (64 niveaux)",
        ));
    }
    serde_json::to_writer(JsonByteBudget(MAX_CONTRACT_BYTES), value).map_err(|_| {
        ContractDefinitionError::SchemaLimitExceeded(
            "taille maximale du document JSON dépassée (1 Mio)",
        )
    })
}

fn within_json_depth(value: &Value, depth: usize) -> bool {
    match value {
        Value::Array(items) => {
            depth < MAX_CONTRACT_JSON_DEPTH
                && items
                    .iter()
                    .all(|child| within_json_depth(child, depth + 1))
        }
        Value::Object(map) => {
            depth < MAX_CONTRACT_JSON_DEPTH
                && map
                    .values()
                    .all(|child| within_json_depth(child, depth + 1))
        }
        _ => true,
    }
}

struct JsonByteBudget(usize);

impl Write for JsonByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Valide un identifiant canonique (`^[a-z0-9]+(?:[._-][a-z0-9]+)*$`, `1..=128`).
pub fn validate_identifier(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_IDENTIFIER_BYTES {
        return false;
    }
    let bytes = raw.as_bytes();
    let Some((&first, &last)) = bytes.first().zip(bytes.last()) else {
        return false;
    };
    if !is_ident_alnum(first) || !is_ident_alnum(last) {
        return false;
    }
    let mut prev_sep = false;
    for &b in bytes {
        if is_ident_alnum(b) {
            prev_sep = false;
        } else if matches!(b, b'.' | b'_' | b'-') {
            if prev_sep {
                return false;
            }
            prev_sep = true;
        } else {
            return false;
        }
    }
    true
}

const fn is_ident_alnum(b: u8) -> bool {
    matches!(b, b'a'..=b'z' | b'0'..=b'9')
}

/// Valide un pointeur JSON de règle contractuelle (RFC 6901 + racines autorisées).
///
/// Les racines autorisées sont `/input`, `/output` (si `allow_output_root`) et `/context`.
///
/// # Errors
/// Retourne [`ContractDefinitionError::InvalidRuleParameters`] si le pointeur est mal formé,
/// dépasse 1024 octets ou vise une racine interdite.
pub fn validate_json_pointer(
    raw: &str,
    allow_output_root: bool,
) -> Result<(), ContractDefinitionError> {
    if raw.is_empty() || raw.len() > MAX_POINTER_BYTES || !raw.starts_with('/') {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "pointeur JSON invalide : {raw}"
        )));
    }
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "échappement JSON Pointer invalide dans : {raw}"
            )));
        }
    }
    let root = raw
        .strip_prefix('/')
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default();
    let allowed = match root {
        "input" | "context" => true,
        "output" => allow_output_root,
        _ => false,
    };
    if !allowed {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "racine de pointeur JSON interdite : {raw}"
        )));
    }
    Ok(())
}

enum StrictJsonRejection {
    Depth,
    DuplicateKey(String),
}

struct StrictBoundedValueSeed<'a> {
    parent_depth: usize,
    rejection: &'a mut Option<StrictJsonRejection>,
}

impl<'de> DeserializeSeed<'de> for StrictBoundedValueSeed<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictBoundedValueSeed<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("une valeur JSON bornée sans clé dupliquée")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(v.into()))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom(format!("nombre flottant JSON invalide : {v}")))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if self.parent_depth >= MAX_CONTRACT_JSON_DEPTH {
            *self.rejection = Some(StrictJsonRejection::Depth);
            return Err(de::Error::custom("profondeur JSON dépassée"));
        }
        let next_depth = self.parent_depth.saturating_add(1);
        let mut items = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictBoundedValueSeed {
            parent_depth: next_depth,
            rejection: self.rejection,
        })? {
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map_access: A) -> Result<Self::Value, A::Error> {
        if self.parent_depth >= MAX_CONTRACT_JSON_DEPTH {
            *self.rejection = Some(StrictJsonRejection::Depth);
            return Err(de::Error::custom("profondeur JSON dépassée"));
        }
        let next_depth = self.parent_depth.saturating_add(1);
        let mut map = Map::new();
        while let Some(key) = map_access.next_key::<String>()? {
            if map.contains_key(&key) {
                *self.rejection = Some(StrictJsonRejection::DuplicateKey(key));
                return Err(de::Error::custom("clé JSON dupliquée"));
            }
            let val = map_access.next_value_seed(StrictBoundedValueSeed {
                parent_depth: next_depth,
                rejection: self.rejection,
            })?;
            map.insert(key, val);
        }
        Ok(Value::Object(map))
    }
}

fn parse_strict_bounded_json(bytes: &[u8]) -> Result<Value, ContractDefinitionError> {
    check_json_bounds_bytes(bytes, MAX_CONTRACT_BYTES, MAX_CONTRACT_JSON_DEPTH)?;
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ContractDefinitionError::InvalidJson(String::from("document non UTF-8")))?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let mut rejection = None;
    let value = StrictBoundedValueSeed {
        parent_depth: 0,
        rejection: &mut rejection,
    }
    .deserialize(&mut deserializer)
    .map_err(|err| match rejection {
        Some(StrictJsonRejection::Depth) => ContractDefinitionError::SchemaLimitExceeded(
            "profondeur JSON maximale dépassée (64 niveaux)",
        ),
        Some(StrictJsonRejection::DuplicateKey(key)) => {
            ContractDefinitionError::InvalidJson(format!("clé JSON dupliquée : {key}"))
        }
        None => ContractDefinitionError::InvalidJson(err.to_string()),
    })?;
    deserializer
        .end()
        .map_err(|err| ContractDefinitionError::InvalidJson(err.to_string()))?;
    Ok(value)
}

/// Parse et valide une définition de contrat (`{ contract_id, version, rules }`) depuis des octets JSON.
///
/// # Errors
/// Retourne [`ContractDefinitionError`] si les bornes, la syntaxe JSON, les clés dupliquées,
/// les champs ou les règles sont invalides.
pub fn validate_contract_definition_bytes(
    bytes: &[u8],
    catalog: ValidatorCatalogVersion,
) -> Result<ValidatedContractDefinition, ContractDefinitionError> {
    let value = parse_strict_bounded_json(bytes)?;
    validate_contract_definition_value(&value, catalog)
}

/// Valide une définition de contrat (`{ contract_id, version, rules }`) déjà décodée en [`Value`].
///
/// # Errors
/// Retourne [`ContractDefinitionError`] si une borne, une structure fermée, un validateur, une phase
/// ou un paramètre est invalide.
pub fn validate_contract_definition_value(
    value: &Value,
    catalog: ValidatorCatalogVersion,
) -> Result<ValidatedContractDefinition, ContractDefinitionError> {
    check_json_bounds_value(value)?;
    let obj = value.as_object().ok_or_else(|| {
        ContractDefinitionError::InvalidRuleParameters(String::from(
            "la définition de contrat doit être un objet JSON",
        ))
    })?;
    if obj.len() != 3 {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("champs inattendus ou manquants dans contract"),
        ));
    }
    let contract_id = required_ident_field(obj, "contract_id")?;
    let version = required_safe_version(obj, "version")?;
    let rules_val = obj.get("rules").and_then(Value::as_array).ok_or_else(|| {
        ContractDefinitionError::InvalidRuleParameters(String::from("contract.rules manquant"))
    })?;
    if rules_val.is_empty() {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("contract.rules ne peut pas être vide"),
        ));
    }
    if rules_val.len() > MAX_CONTRACT_RULES {
        return Err(ContractDefinitionError::SchemaLimitExceeded(
            "nombre maximal de règles par contrat dépassé (128)",
        ));
    }

    let mut rules = Vec::with_capacity(rules_val.len());
    let mut seen_ids = BTreeSet::new();
    let mut slots = BTreeSet::new();
    let mut min_catalog = ValidatorCatalogVersion::V1;

    for raw_rule in rules_val {
        let validated = validate_rule_value(raw_rule, catalog)?;
        if !seen_ids.insert(validated.id.clone()) {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "identifiant de règle en double : {}",
                validated.id
            )));
        }
        if validated.validator.min_catalog_version() > min_catalog {
            min_catalog = validated.validator.min_catalog_version();
        }
        match &validated.parameters {
            RuleParameters::TestExecutionMatches {
                expectation_slot, ..
            }
            | RuleParameters::ClaimPredicateMatches {
                expectation_slot, ..
            } => {
                let _ = slots.insert(expectation_slot.clone());
            }
            _ => {}
        }
        rules.push(validated);
    }

    let digest = canonical_rfc8785_sha256(value)?;
    Ok(ValidatedContractDefinition {
        contract_id,
        version,
        rules,
        required_expectation_slots: slots.into_iter().collect(),
        required_catalog_version: min_catalog,
        digest,
    })
}

/// Valide une règle contractuelle individuelle dans la version de catalogue indiquée.
///
/// # Errors
/// Retourne [`ContractDefinitionError`] si la règle est mal formée ou hors catalogue.
pub fn validate_rule_value(
    value: &Value,
    catalog: ValidatorCatalogVersion,
) -> Result<ValidatedContractRule, ContractDefinitionError> {
    let obj = value.as_object().ok_or_else(|| {
        ContractDefinitionError::InvalidRuleParameters(String::from(
            "une règle contractuelle doit être un objet JSON",
        ))
    })?;
    if obj.len() != 6 {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("une règle doit contenir exactement 6 champs fermés"),
        ));
    }
    let id = required_ident_field(obj, "id")?;
    let validator_name = required_str_field(obj, "validator")?;
    let validator = ValidatorKind::parse_for_catalog(validator_name, catalog)?;
    let phase = RulePhase::parse(required_str_field(obj, "phase")?)?;
    let severity = match required_str_field(obj, "severity")? {
        "required" => RuleSeverity::Required,
        "informational" => RuleSeverity::Informational,
        other => {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "sévérité de règle invalide : {other}"
            )));
        }
    };
    let on_unknown = match required_str_field(obj, "on_unknown")? {
        "block" => OnUnknown::Block,
        "fail" => OnUnknown::Fail,
        other => {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "politique on_unknown invalide : {other}"
            )));
        }
    };
    let params_obj = obj
        .get("parameters")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "champ parameters manquant ou non objet",
            ))
        })?;
    let parameters = validate_rule_parameters(validator, phase, params_obj)?;
    let digest = canonical_rfc8785_sha256(value)?;
    Ok(ValidatedContractRule {
        id,
        validator,
        phase,
        severity,
        on_unknown,
        parameters,
        raw: value.clone(),
        digest,
    })
}

fn validate_rule_parameters(
    validator: ValidatorKind,
    phase: RulePhase,
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    match validator {
        ValidatorKind::JsonSchema => validate_json_schema_params(params),
        ValidatorKind::ArtifactPresent => {
            require_field_count(params, 1, "artifact_present")?;
            let output_pointer = required_pointer(params, "output_pointer", true)?;
            Ok(RuleParameters::ArtifactPresent { output_pointer })
        }
        ValidatorKind::ArtifactDigest => {
            require_field_count(params, 2, "artifact_digest")?;
            let output_pointer = required_pointer(params, "output_pointer", true)?;
            let expected_digest_pointer =
                required_pointer(params, "expected_digest_pointer", false)?;
            Ok(RuleParameters::ArtifactDigest {
                output_pointer,
                expected_digest_pointer,
            })
        }
        ValidatorKind::PathWithinScope => {
            require_field_count(params, 1, "path_within_scope")?;
            let resource_pointer = required_pointer(params, "resource_pointer", true)?;
            Ok(RuleParameters::PathWithinScope { resource_pointer })
        }
        ValidatorKind::GitSnapshotMatches => {
            require_field_count(params, 2, "git_snapshot_matches")?;
            let evidence_pointer = required_pointer(params, "evidence_pointer", true)?;
            let expected_snapshot_pointer =
                required_pointer(params, "expected_snapshot_pointer", false)?;
            Ok(RuleParameters::GitSnapshotMatches {
                evidence_pointer,
                expected_snapshot_pointer,
            })
        }
        ValidatorKind::ObservedProcessExit => validate_observed_process_exit_params(params),
        ValidatorKind::TestObservationMatches => validate_test_observation_params(params),
        ValidatorKind::ClaimEvidenceLinks => validate_claim_links_params(params),
        ValidatorKind::DiffWithinScope => {
            require_field_count(params, 1, "diff_within_scope")?;
            let diff_pointer = required_pointer(params, "diff_pointer", true)?;
            Ok(RuleParameters::DiffWithinScope { diff_pointer })
        }
        ValidatorKind::IntegrationObserved => {
            require_field_count(params, 3, "integration_observed")?;
            let observation_pointer = required_pointer(params, "observation_pointer", true)?;
            let target_ref_pointer = required_pointer(params, "target_ref_pointer", false)?;
            let expected_commits_pointer =
                required_pointer(params, "expected_commits_pointer", false)?;
            Ok(RuleParameters::IntegrationObserved {
                observation_pointer,
                target_ref_pointer,
                expected_commits_pointer,
            })
        }
        ValidatorKind::DiscoveryReceiptPresent => validate_discovery_receipt_params(params),
        ValidatorKind::TestExecutionMatches => validate_test_execution_params(phase, params),
        ValidatorKind::ClaimPredicateMatches => validate_claim_predicate_params(phase, params),
    }
}

fn validate_test_execution_params(
    phase: RulePhase,
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    if !matches!(phase, RulePhase::PostAction | RulePhase::Completion) {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "test_execution_matches interdit en phase {}",
            phase.as_str()
        )));
    }
    require_field_count(params, 2, "test_execution_matches")?;
    let observation_pointer = required_pointer(params, "observation_pointer", true)?;
    let expectation_slot = required_ident_field(params, "expectation_slot")?;
    Ok(RuleParameters::TestExecutionMatches {
        observation_pointer,
        expectation_slot,
    })
}

fn validate_claim_predicate_params(
    phase: RulePhase,
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    if !matches!(phase, RulePhase::PostAction | RulePhase::Completion) {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "claim_predicate_matches interdit en phase {}",
            phase.as_str()
        )));
    }
    require_field_count(params, 3, "claim_predicate_matches")?;
    let claim_pointer = required_pointer(params, "claim_pointer", true)?;
    let expectation_slot = required_ident_field(params, "expectation_slot")?;
    let pred_obj = params
        .get("predicate_ref")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "predicate_ref doit être un objet",
            ))
        })?;
    if pred_obj.len() != 2 {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("predicate_ref doit contenir exactement id et version"),
        ));
    }
    let pred_id = required_str_field(pred_obj, "id")?;
    let pred_ver = required_safe_version(pred_obj, "version")?;
    let predicate_ref = PredicateRef::parse(pred_id, pred_ver)?;
    Ok(RuleParameters::ClaimPredicateMatches {
        claim_pointer,
        expectation_slot,
        predicate_ref,
    })
}

fn validate_json_schema_params(
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    require_field_count(params, 1, "json_schema")?;
    let target = match required_str_field(params, "target")? {
        "input" => SchemaTarget::Input,
        "output" => SchemaTarget::Output,
        other => {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "cible json_schema invalide : {other}"
            )));
        }
    };
    Ok(RuleParameters::JsonSchema { target })
}

fn validate_observed_process_exit_params(
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    require_field_count(params, 2, "observed_process_exit")?;
    let observation_pointer = required_pointer(params, "observation_pointer", true)?;
    let code_i64 = params
        .get("expected_exit_code")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "expected_exit_code entier requis",
            ))
        })?;
    let expected_exit_code = i32::try_from(code_i64).map_err(|_| {
        ContractDefinitionError::InvalidRuleParameters(String::from(
            "expected_exit_code hors plage i32",
        ))
    })?;
    Ok(RuleParameters::ObservedProcessExit {
        observation_pointer,
        expected_exit_code,
    })
}

fn validate_test_observation_params(
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    require_field_count(params, 5, "test_observation_matches")?;
    let observation_pointer = required_pointer(params, "observation_pointer", true)?;
    let expected_snapshot_pointer = required_pointer(params, "expected_snapshot_pointer", false)?;
    let parser_obj = params
        .get("parser_ref")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "parser_ref doit être un objet",
            ))
        })?;
    if parser_obj.len() != 2 {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("parser_ref doit contenir exactement id et version"),
        ));
    }
    let parser_id = required_ident_field(parser_obj, "id")?;
    let parser_version = required_safe_version(parser_obj, "version")?;
    let min_cases_u64 = params
        .get("min_cases")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "min_cases entier positif ou nul requis",
            ))
        })?;
    let min_cases = u32::try_from(min_cases_u64)
        .ok()
        .filter(|&n| n <= 1_000_000)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "min_cases doit être compris entre 0 et 1000000",
            ))
        })?;
    let require_all_passed = params
        .get("require_all_passed")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "require_all_passed booléen requis",
            ))
        })?;
    Ok(RuleParameters::TestObservationMatches {
        observation_pointer,
        expected_snapshot_pointer,
        parser_id,
        parser_version,
        min_cases,
        require_all_passed,
    })
}

fn validate_claim_links_params(
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    require_field_count(params, 2, "claim_evidence_links")?;
    let claim_pointer = required_pointer(params, "claim_pointer", true)?;
    let require_snapshot_match = params
        .get("require_snapshot_match")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "require_snapshot_match booléen requis",
            ))
        })?;
    Ok(RuleParameters::ClaimEvidenceLinks {
        claim_pointer,
        require_snapshot_match,
    })
}

fn validate_discovery_receipt_params(
    params: &serde_json::Map<String, Value>,
) -> Result<RuleParameters, ContractDefinitionError> {
    require_field_count(params, 3, "discovery_receipt_present")?;
    let kinds_arr = params
        .get("resource_kinds")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from("resource_kinds manquant"))
        })?;
    if kinds_arr.is_empty() || kinds_arr.len() > 11 {
        return Err(ContractDefinitionError::InvalidRuleParameters(
            String::from("resource_kinds doit contenir entre 1 et 11 éléments"),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut resource_kinds = Vec::with_capacity(kinds_arr.len());
    for item in kinds_arr {
        let kind = item.as_str().ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "resource_kinds doit contenir des chaînes",
            ))
        })?;
        if !matches!(
            kind,
            "function"
                | "helper"
                | "class"
                | "component"
                | "api"
                | "contract"
                | "test"
                | "skill"
                | "role"
                | "automation"
                | "technical_resource"
        ) || !seen.insert(kind)
        {
            return Err(ContractDefinitionError::InvalidRuleParameters(format!(
                "catégorie de découverte invalide ou dupliquée : {kind}"
            )));
        }
        resource_kinds.push(kind.to_owned());
    }
    let require_prior_event = params
        .get("require_prior_event")
        .and_then(Value::as_bool)
        .filter(|&v| v)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "require_prior_event doit valoir true",
            ))
        })?;
    let require_decision = params
        .get("require_decision")
        .and_then(Value::as_bool)
        .filter(|&v| v)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidRuleParameters(String::from(
                "require_decision doit valoir true",
            ))
        })?;
    Ok(RuleParameters::DiscoveryReceiptPresent {
        resource_kinds,
        require_prior_event,
        require_decision,
    })
}

/// Parse et valide un profil de contrat (`unleash.contract-profile.v1`) depuis des octets JSON.
///
/// # Errors
/// Retourne [`ContractDefinitionError`] en cas de dépassement de limites, clé dupliquée ou format invalide.
pub fn validate_contract_profile_bytes(
    bytes: &[u8],
) -> Result<ValidatedContractProfile, ContractDefinitionError> {
    let value = parse_strict_bounded_json(bytes)?;
    validate_contract_profile_value(&value)
}

/// Valide un profil de contrat (`unleash.contract-profile.v1`) déjà décodé en [`Value`].
///
/// # Errors
/// Retourne [`ContractDefinitionError`] si une borne, un champ fermé ou un digest est invalide.
pub fn validate_contract_profile_value(
    value: &Value,
) -> Result<ValidatedContractProfile, ContractDefinitionError> {
    check_json_bounds_value(value)?;
    let obj = value.as_object().ok_or_else(|| {
        ContractDefinitionError::InvalidContractProfile(String::from(
            "le profil contractuel doit être un objet JSON",
        ))
    })?;
    if obj.len() != 9 {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("champs manquants ou inconnus dans contract-profile"),
        ));
    }
    if required_str_field(obj, "schema_version")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?
        != "unleash.contract-profile.v1"
    {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("schema_version attendu : unleash.contract-profile.v1"),
        ));
    }
    if required_str_field(obj, "canonicalization")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?
        != "RFC8785"
    {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("canonicalization attendu : RFC8785"),
        ));
    }
    let profile_id = required_ident_field(obj, "profile_id")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?;
    let version = required_safe_version(obj, "version")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?;
    let input_schema_sha256 = required_hex_sha256(obj, "input_schema_sha256")?;
    let output_schema_sha256 = required_hex_sha256(obj, "output_schema_sha256")?;
    let required_rules = parse_profile_required_rules(obj)?;
    let allowed_extension_validators = parse_profile_allowed_validators(obj)?;
    let exec_versions = parse_execution_versions(obj)?;
    let digest = canonical_rfc8785_sha256(value)?;
    Ok(ValidatedContractProfile {
        profile_id,
        version,
        input_schema_sha256,
        output_schema_sha256,
        required_rules,
        allowed_extension_validators,
        execution_versions: exec_versions,
        digest,
    })
}

fn parse_profile_required_rules(
    obj: &serde_json::Map<String, Value>,
) -> Result<Vec<RequiredRuleDigest>, ContractDefinitionError> {
    let req_arr = obj
        .get("required_rules")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(String::from(
                "required_rules manquant ou non tableau",
            ))
        })?;
    if req_arr.is_empty() {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("required_rules ne peut pas être vide"),
        ));
    }
    if req_arr.len() > MAX_CONTRACT_RULES {
        return Err(ContractDefinitionError::SchemaLimitExceeded(
            "nombre maximal de règles dans required_rules dépassé (128)",
        ));
    }
    let mut seen_req = BTreeSet::new();
    let mut required_rules = Vec::with_capacity(req_arr.len());
    for item in req_arr {
        let item_obj = item.as_object().ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(String::from(
                "chaque entrée de required_rules doit être un objet",
            ))
        })?;
        if item_obj.len() != 2 {
            return Err(ContractDefinitionError::InvalidContractProfile(
                String::from("required_rules[] doit contenir exactement id et sha256"),
            ));
        }
        let id = required_ident_field(item_obj, "id")
            .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?;
        if !seen_req.insert(id.clone()) {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "identifiant de règle obligatoire en double : {id}"
            )));
        }
        let sha256 = required_hex_sha256(item_obj, "sha256")?;
        required_rules.push(RequiredRuleDigest { id, sha256 });
    }
    Ok(required_rules)
}

fn parse_profile_allowed_validators(
    obj: &serde_json::Map<String, Value>,
) -> Result<Vec<ValidatorKind>, ContractDefinitionError> {
    let ext_arr = obj
        .get("allowed_extension_validators")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(String::from(
                "allowed_extension_validators manquant ou non tableau",
            ))
        })?;
    if ext_arr.len() > 13 {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("allowed_extension_validators dépasse la taille du catalogue (13)"),
        ));
    }
    let mut seen_ext = BTreeSet::new();
    let mut allowed_extension_validators = Vec::with_capacity(ext_arr.len());
    for item in ext_arr {
        let name = item.as_str().ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(String::from(
                "allowed_extension_validators doit contenir des chaînes",
            ))
        })?;
        let kind = ValidatorKind::parse_for_catalog(name, ValidatorCatalogVersion::V2)?;
        if !seen_ext.insert(kind) {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "validateur d'extension dupliqué : {name}"
            )));
        }
        allowed_extension_validators.push(kind);
    }
    Ok(allowed_extension_validators)
}

fn parse_execution_versions(
    profile_obj: &serde_json::Map<String, Value>,
) -> Result<ExecutionVersionsPin, ContractDefinitionError> {
    let ev = profile_obj
        .get("execution_versions")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(String::from(
                "execution_versions manquant ou non objet",
            ))
        })?;
    if ev.len() != 3 {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("execution_versions doit contenir compiler, evaluator, validator_catalog"),
        ));
    }
    let compiler = parse_component_ref(ev, "compiler")?;
    let evaluator = parse_component_ref(ev, "evaluator")?;
    let validator_catalog = parse_component_ref(ev, "validator_catalog")?;
    if validator_catalog.id != "validator-catalog" {
        return Err(ContractDefinitionError::InvalidContractProfile(format!(
            "validator_catalog.id inattendu : {}",
            validator_catalog.id
        )));
    }
    let _ = ValidatorCatalogVersion::from_u64(validator_catalog.version)?;
    Ok(ExecutionVersionsPin {
        compiler,
        evaluator,
        validator_catalog,
    })
}

fn parse_component_ref(
    parent: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<VersionedComponentRef, ContractDefinitionError> {
    let obj = parent
        .get(field)
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ContractDefinitionError::InvalidContractProfile(format!("{field} manquant"))
        })?;
    if obj.len() != 2 {
        return Err(ContractDefinitionError::InvalidContractProfile(format!(
            "{field} doit contenir id et version"
        )));
    }
    let id = required_ident_field(obj, "id")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?;
    let version = required_safe_version(obj, "version")
        .map_err(|e| ContractDefinitionError::InvalidContractProfile(e.to_string()))?;
    Ok(VersionedComponentRef { id, version })
}

/// Vérifie la compatibilité exacte d'un contrat de skill contre un profil épinglé
/// (`unleash.contract-profile.v1`), ses schémas d'entrée/sortie et sa version de catalogue.
///
/// # Errors
/// Retourne [`ContractDefinitionError`] si une empreinte, une règle obligatoire, une extension
/// ou la version du catalogue diverge du profil.
pub fn verify_contract_against_profile(
    contract: &ValidatedContractDefinition,
    profile: &ValidatedContractProfile,
    input_schema: &Value,
    output_schema: &Value,
) -> Result<(), ContractDefinitionError> {
    if contract.contract_id != profile.profile_id || contract.version != profile.version {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("identité ou version du contrat diverge du profil"),
        ));
    }
    let catalog =
        ValidatorCatalogVersion::from_u64(profile.execution_versions.validator_catalog.version)?;
    if contract.required_catalog_version > catalog {
        return Err(ContractDefinitionError::UnknownValidator(String::from(
            "une règle exige validator-catalog v2 absent du profil épinglé",
        )));
    }
    if canonical_rfc8785_sha256(input_schema)? != profile.input_schema_sha256
        || canonical_rfc8785_sha256(output_schema)? != profile.output_schema_sha256
    {
        return Err(ContractDefinitionError::InvalidContractProfile(
            String::from("empreinte input_schema ou output_schema diverge du profil"),
        ));
    }
    let mut required_ids = BTreeSet::new();
    for req in &profile.required_rules {
        if !required_ids.insert(req.id.as_str()) {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "règle obligatoire dupliquée dans le profil : {}",
                req.id
            )));
        }
        let Some(candidate) = contract.rules.iter().find(|r| r.id == req.id) else {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "règle obligatoire absente du contrat : {}",
                req.id
            )));
        };
        if candidate.digest != req.sha256 {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "empreinte de la règle {} diverge du profil",
                req.id
            )));
        }
    }
    for rule in &contract.rules {
        if required_ids.contains(rule.id.as_str()) {
            continue;
        }
        if rule.severity != RuleSeverity::Required
            || !profile
                .allowed_extension_validators
                .contains(&rule.validator)
        {
            return Err(ContractDefinitionError::InvalidContractProfile(format!(
                "règle d'extension {} non autorisée par le profil",
                rule.id
            )));
        }
    }
    Ok(())
}

fn require_field_count(
    params: &serde_json::Map<String, Value>,
    expected: usize,
    validator: &str,
) -> Result<(), ContractDefinitionError> {
    if params.len() != expected {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "nombre de paramètres invalide pour {validator}"
        )));
    }
    Ok(())
}

fn required_str_field<'a>(
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a str, ContractDefinitionError> {
    obj.get(field).and_then(Value::as_str).ok_or_else(|| {
        ContractDefinitionError::InvalidRuleParameters(format!(
            "champ chaîne requis absent : {field}"
        ))
    })
}

fn required_ident_field(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<String, ContractDefinitionError> {
    let raw = required_str_field(obj, field)?;
    if !validate_identifier(raw) {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "identifiant invalide pour {field} : {raw}"
        )));
    }
    Ok(raw.to_owned())
}

fn required_pointer(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    allow_output_root: bool,
) -> Result<String, ContractDefinitionError> {
    let raw = required_str_field(obj, field)?;
    validate_json_pointer(raw, allow_output_root)?;
    Ok(raw.to_owned())
}

fn required_safe_version(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<u64, ContractDefinitionError> {
    let val = obj.get(field).and_then(Value::as_u64).ok_or_else(|| {
        ContractDefinitionError::InvalidRuleParameters(format!(
            "version entière positive requise pour {field}"
        ))
    })?;
    if val == 0 || val > MAX_SAFE_JSON_INTEGER {
        return Err(ContractDefinitionError::InvalidRuleParameters(format!(
            "version hors bornes pour {field} : {val}"
        )));
    }
    Ok(val)
}

fn required_hex_sha256(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Sha256Digest, ContractDefinitionError> {
    let raw = obj.get(field).and_then(Value::as_str).ok_or_else(|| {
        ContractDefinitionError::InvalidContractProfile(format!(
            "empreinte SHA-256 manquante pour {field}"
        ))
    })?;
    Sha256Digest::parse_hex(raw).map_err(|_| {
        ContractDefinitionError::InvalidContractProfile(format!(
            "empreinte SHA-256 hexadécimale invalide pour {field}"
        ))
    })
}
