// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-C2 — parseurs bornés des observations de test (`JUnit` XML, Go Test JSON).

mod go_test_json;
mod junit_xml;

use serde::{Deserialize, Serialize};
use unleash_domain::Sha256Digest;

pub use go_test_json::{MAX_GO_TEST_LINES, parse_go_test_json};
pub use junit_xml::{
    MAX_JUNIT_ATTRS_PER_TAG, MAX_JUNIT_XML_DEPTH, MAX_JUNIT_XML_ELEMENTS, parse_junit_xml,
};

/// Taille maximale acceptée pour la sortie brute d'un rapport de test (4 Mio).
pub const MAX_TEST_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// Nombre maximal de cas de tests conservés par rapport.
pub const MAX_PARSED_CASES: usize = 200_000;

/// État de complétude du parsing d'une observation de tests (`test-execution-observation.schema.json`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseState {
    /// Flux intégralement parsé et cohérent.
    Complete,
    /// Flux tronqué, corrompu ou format non probant (`cargo test` texte / libtest JSON instable).
    Incomplete,
    /// Parseur inconnu, ressource dépassant les bornes ou contenu dangereux (XXE/DOCTYPE).
    Unavailable,
}

/// Issue d'un cas de test unitaire extrait d'un rapport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TestCaseOutcome {
    /// Cas réussi.
    Passed,
    /// Cas en échec d'assertion (`<failure>` ou Go `fail`).
    Failed,
    /// Cas en erreur d'exécution (`<error>`).
    Errored,
    /// Cas ignoré (`<skipped>` ou Go `skip`).
    Skipped,
}

/// Compteurs agrégés conformes à `test-execution-observation.schema.json` (`total = passed + failed + skipped`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseCounts {
    /// Nombre total de cas observés.
    pub total: u32,
    /// Cas réussis.
    pub passed: u32,
    /// Cas en échec ou en erreur.
    pub failed: u32,
    /// Cas ignorés.
    pub skipped: u32,
}

impl CaseCounts {
    /// Vérifie la cohérence interne des compteurs (`total == passed + failed + skipped` et bornes <= `1_000_000`).
    pub const fn is_consistent(self) -> bool {
        self.total <= 1_000_000
            && self.passed <= 1_000_000
            && self.failed <= 1_000_000
            && self.skipped <= 1_000_000
            && self.passed + self.failed + self.skipped == self.total
    }
}

/// Détail déterministe d'un cas de test extrait par le parseur.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedTestCase {
    /// Nom de la suite `JUnit` ou du paquet Go.
    pub suite: Option<String>,
    /// Classe ou module associé.
    pub classname: Option<String>,
    /// Nom du cas de test.
    pub name: String,
    /// Issue observée du cas.
    pub outcome: TestCaseOutcome,
    /// Message d'échec, d'erreur ou d'omission éventuel.
    pub message: Option<String>,
}

/// Issue d'un paquet Go au niveau paquet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageOutcome {
    /// Paquet réussi.
    Passed,
    /// Paquet en échec (`TestMain`, panic hors test ou erreur de build).
    Failed,
    /// Paquet ignoré (`[no test files]`).
    Skipped,
}

/// Résultat d'un paquet extrait d'un flux `go test -json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedPackageOutcome {
    /// Nom du paquet Go.
    pub package: String,
    /// Issue au niveau paquet.
    pub outcome: PackageOutcome,
}

/// Résultat complet d'un parseur versionné sur les octets bruts d'un rapport de test.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedTestReport {
    /// Identifiant du parseur sélectionné.
    pub parser_id: String,
    /// Version du parseur.
    pub parser_version: u64,
    /// Complétude du parsing.
    pub parse_state: ParseState,
    /// Compteurs agrégés (`Some` uniquement quand `parse_state == Complete`).
    pub counts: Option<CaseCounts>,
    /// Nombre de cas en `<error>` `JUnit` (comptabilisés aussi dans `counts.failed`).
    pub errored_count: u32,
    /// Liste déterministe des cas parsés dans l'ordre du flux.
    pub cases: Vec<ParsedTestCase>,
    /// Résultats de paquets (renseigné pour `parser.go-test-json`).
    pub packages: Vec<ParsedPackageOutcome>,
    /// Indique un échec au niveau paquet (ex. `TestMain` / `build-fail`), même sans cas en échec.
    pub has_package_failure: bool,
    /// Diagnostic structuré lorsque le parsing est incomplet ou indisponible.
    pub diagnostic: Option<String>,
    /// Empreinte SHA-256 des octets bruts observés.
    pub report_sha256: Sha256Digest,
}

/// Sélectionne et exécute un parseur versionné V1 sur une sortie brute de tests.
///
/// - `("parser.junit-xml", 1)` : parseur `JUnit` XML borné et sans XXE/DOCTYPE.
/// - `("parser.go-test-json", 1)` : parseur NDJSON `go test -json`.
/// - `("parser.cargo-test-text" | "parser.libtest-json", _)` : retourne toujours `Incomplete`
///   conformément à la spécification V1 (`contract-enforcement.md`).
/// - Tout autre parseur retourne `Unavailable`.
#[must_use]
pub fn parse_test_report(parser_id: &str, parser_version: u64, bytes: &[u8]) -> ParsedTestReport {
    match (parser_id, parser_version) {
        ("parser.junit-xml", 1) => parse_junit_xml(bytes),
        ("parser.go-test-json", 1) => parse_go_test_json(bytes),
        ("parser.cargo-test-text" | "parser.libtest-json", _) => ParsedTestReport {
            parser_id: parser_id.to_owned(),
            parser_version,
            parse_state: ParseState::Incomplete,
            counts: None,
            errored_count: 0,
            cases: Vec::new(),
            packages: Vec::new(),
            has_package_failure: false,
            diagnostic: Some(String::from(
                "format texte cargo test ou libtest JSON instable non probant en V1",
            )),
            report_sha256: Sha256Digest::from_bytes(bytes),
        },
        _ => ParsedTestReport {
            parser_id: parser_id.to_owned(),
            parser_version,
            parse_state: ParseState::Unavailable,
            counts: None,
            errored_count: 0,
            cases: Vec::new(),
            packages: Vec::new(),
            has_package_failure: false,
            diagnostic: Some(format!("parseur inconnu : {parser_id}@{parser_version}")),
            report_sha256: Sha256Digest::from_bytes(bytes),
        },
    }
}
