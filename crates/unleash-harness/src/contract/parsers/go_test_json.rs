// SPDX-License-Identifier: Apache-2.0
//! Parseur borné NDJSON pour `parser.go-test-json` v1 (`go test -json`).

use std::collections::BTreeMap;

use serde::Deserialize;
use unleash_domain::Sha256Digest;

use super::{
    CaseCounts, MAX_PARSED_CASES, MAX_TEST_OUTPUT_BYTES, PackageOutcome, ParseState,
    ParsedPackageOutcome, ParsedTestCase, ParsedTestReport, TestCaseOutcome,
};

/// Nombre maximal de lignes NDJSON acceptées pour un flux `go test -json`.
pub const MAX_GO_TEST_LINES: usize = 200_000;
/// Longueur maximale conservée pour un identifiant de paquet ou de test.
const MAX_GO_IDENT_BYTES: usize = 512;
/// Longueur maximale conservée pour la sortie d'un test en échec.
const MAX_GO_OUTPUT_BYTES: usize = 4096;
/// Budget mémoire maximal des cas conservés en mémoire (16 Mio).
const MAX_GO_RETAINED_CASE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoTestEvent {
    #[serde(rename = "Time")]
    _time: Option<String>,
    #[serde(rename = "Action")]
    action: String,
    #[serde(rename = "Package")]
    package: Option<String>,
    #[serde(rename = "Test")]
    test: Option<String>,
    #[serde(rename = "Elapsed")]
    _elapsed: Option<f64>,
    #[serde(rename = "Output")]
    output: Option<String>,
    #[serde(rename = "ImportPath")]
    import_path: Option<String>,
    #[serde(rename = "FailedBuild")]
    _failed_build: Option<String>,
}

struct TestState {
    package: String,
    name: String,
    outcome: Option<TestCaseOutcome>,
    output: String,
}

struct PackageState {
    name: String,
    outcome: Option<PackageOutcome>,
    build_failed: bool,
}

/// Parse un flux NDJSON produit par `go test -json` en vérifiant la complétude
/// au niveau des tests et des paquets.
#[expect(
    clippy::too_many_lines,
    reason = "Machine à états complète pour événements test-level et package-level Go test2json"
)]
pub fn parse_go_test_json(bytes: &[u8]) -> ParsedTestReport {
    let report_sha256 = Sha256Digest::from_bytes(bytes);
    if bytes.len() > MAX_TEST_OUTPUT_BYTES {
        return bad_report(
            report_sha256,
            ParseState::Unavailable,
            "flux go test -json dépasse la limite de 4 Mio",
        );
    }
    if bytes.contains(&0) {
        return bad_report(
            report_sha256,
            ParseState::Unavailable,
            "octet NUL interdit dans flux go test -json",
        );
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bad_report(
            report_sha256,
            ParseState::Unavailable,
            "flux go test -json non UTF-8",
        );
    };
    if text.trim().is_empty() {
        return bad_report(
            report_sha256,
            ParseState::Incomplete,
            "flux go test -json vide",
        );
    }

    let mut packages: Vec<PackageState> = Vec::new();
    let mut pkg_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut tests: Vec<TestState> = Vec::new();
    let mut test_index: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut retained_case_bytes: usize = 0;
    let mut build_failed = false;

    for (line_idx, raw_line) in text.lines().enumerate() {
        if line_idx >= MAX_GO_TEST_LINES {
            return bad_report(
                report_sha256,
                ParseState::Unavailable,
                "nombre maximal de lignes go test -json dépassé",
            );
        }
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<GoTestEvent>(line) else {
            return bad_report(
                report_sha256,
                ParseState::Incomplete,
                &format!("ligne NDJSON invalide à la ligne {}", line_idx + 1),
            );
        };

        if ev.action == "build-output" {
            continue;
        }
        if ev.action == "build-fail" {
            build_failed = true;
            if let Some(pkg) = ev
                .package
                .as_deref()
                .or(ev.import_path.as_deref())
                .map(|s| s.split(' ').next().unwrap_or(s))
                .filter(|s| !s.is_empty())
            {
                let p_idx = ensure_package(&mut packages, &mut pkg_index, pkg);
                if let Some(pkg_entry) = packages.get_mut(p_idx) {
                    pkg_entry.build_failed = true;
                }
            }
            continue;
        }

        let Some(pkg) = ev.package.as_deref().filter(|s| !s.is_empty()) else {
            return bad_report(
                report_sha256,
                ParseState::Incomplete,
                &format!("champ Package manquant à la ligne {}", line_idx + 1),
            );
        };
        let p_idx = ensure_package(&mut packages, &mut pkg_index, pkg);

        if let Some(test_name) = ev.test.as_deref().filter(|s| !s.is_empty()) {
            let Some(t_idx) = ensure_test(
                &mut tests,
                &mut test_index,
                &mut retained_case_bytes,
                pkg,
                test_name,
                ev.action == "run",
            ) else {
                return bad_report(
                    report_sha256,
                    ParseState::Unavailable,
                    "nombre maximal ou budget mémoire des cas go test dépassé",
                );
            };
            let Some(test_entry) = tests.get_mut(t_idx) else {
                return bad_report(
                    report_sha256,
                    ParseState::Incomplete,
                    "index test interne invalide",
                );
            };
            match ev.action.as_str() {
                "run" | "pause" | "cont" | "bench" => {}
                "output" => {
                    if let Some(out) = ev.output.as_deref() {
                        let prev_len = test_entry.output.len();
                        append_bounded(&mut test_entry.output, out, MAX_GO_OUTPUT_BYTES);
                        let added = test_entry.output.len().saturating_sub(prev_len);
                        let next_bytes = retained_case_bytes.saturating_add(added);
                        if next_bytes > MAX_GO_RETAINED_CASE_BYTES {
                            return bad_report(
                                report_sha256,
                                ParseState::Unavailable,
                                "budget mémoire des cas go test dépassé (16 Mio)",
                            );
                        }
                        retained_case_bytes = next_bytes;
                    }
                }
                "pass" => {
                    if let Err(msg) = set_test_outcome(test_entry, TestCaseOutcome::Passed) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                "fail" => {
                    if let Err(msg) = set_test_outcome(test_entry, TestCaseOutcome::Failed) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                "skip" => {
                    if let Err(msg) = set_test_outcome(test_entry, TestCaseOutcome::Skipped) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                _ => {
                    return bad_report(
                        report_sha256,
                        ParseState::Incomplete,
                        &format!("action go test inconnue : {}", ev.action),
                    );
                }
            }
        } else {
            let Some(pkg_entry) = packages.get_mut(p_idx) else {
                return bad_report(
                    report_sha256,
                    ParseState::Incomplete,
                    "index paquet interne invalide",
                );
            };
            match ev.action.as_str() {
                "start" | "output" => {}
                "pass" => {
                    if let Err(msg) = set_package_outcome(pkg_entry, PackageOutcome::Passed) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                "fail" => {
                    if let Err(msg) = set_package_outcome(pkg_entry, PackageOutcome::Failed) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                "skip" => {
                    if let Err(msg) = set_package_outcome(pkg_entry, PackageOutcome::Skipped) {
                        return bad_report(report_sha256, ParseState::Incomplete, msg);
                    }
                }
                _ => {
                    return bad_report(
                        report_sha256,
                        ParseState::Incomplete,
                        &format!("action package go test inconnue : {}", ev.action),
                    );
                }
            }
        }
    }

    if packages.is_empty() && tests.is_empty() && !build_failed {
        return bad_report(
            report_sha256,
            ParseState::Incomplete,
            "flux go test -json sans événement de test ou de paquet terminal",
        );
    }

    for test in &tests {
        if test.outcome.is_none() {
            return bad_report(
                report_sha256,
                ParseState::Incomplete,
                &format!(
                    "flux go test tronqué : test {} ({}) sans résultat terminal",
                    test.name, test.package
                ),
            );
        }
    }
    for pkg in &packages {
        if !pkg.build_failed && pkg.outcome.is_none() {
            return bad_report(
                report_sha256,
                ParseState::Incomplete,
                &format!(
                    "flux go test tronqué : paquet {} sans événement terminal pass/fail/skip",
                    pkg.name
                ),
            );
        }
    }

    let mut passed: u32 = 0;
    let mut failed: u32 = 0;
    let mut skipped: u32 = 0;
    let mut cases = Vec::with_capacity(tests.len());
    for test in tests {
        let outcome = test.outcome.unwrap_or(TestCaseOutcome::Failed);
        match outcome {
            TestCaseOutcome::Passed => passed = passed.saturating_add(1),
            TestCaseOutcome::Failed | TestCaseOutcome::Errored => {
                failed = failed.saturating_add(1);
            }
            TestCaseOutcome::Skipped => skipped = skipped.saturating_add(1),
        }
        let message = (!test.output.trim().is_empty() && outcome == TestCaseOutcome::Failed)
            .then(|| test.output.trim().to_owned());
        cases.push(ParsedTestCase {
            suite: Some(test.package),
            classname: None,
            name: test.name,
            outcome,
            message,
        });
    }

    let mut pkg_outcomes = Vec::with_capacity(packages.len());
    let mut has_package_failure = build_failed;
    for pkg in packages {
        if let Some(outcome) = pkg.outcome {
            if outcome == PackageOutcome::Passed && failed > 0 {
                // Vérifie si un test de ce paquet précis a échoué malgré un pass paquet.
                let pkg_has_fail = cases.iter().any(|c| {
                    c.suite.as_deref() == Some(pkg.name.as_str())
                        && matches!(
                            c.outcome,
                            TestCaseOutcome::Failed | TestCaseOutcome::Errored
                        )
                });
                if pkg_has_fail {
                    return bad_report(
                        report_sha256,
                        ParseState::Incomplete,
                        &format!(
                            "flux go test incohérent : paquet {} déclaré pass malgré un test en échec",
                            pkg.name
                        ),
                    );
                }
            }
            if outcome == PackageOutcome::Failed {
                has_package_failure = true;
            }
            pkg_outcomes.push(ParsedPackageOutcome {
                package: pkg.name,
                outcome,
            });
        }
    }

    let total = passed.saturating_add(failed).saturating_add(skipped);
    ParsedTestReport {
        parser_id: String::from("parser.go-test-json"),
        parser_version: 1,
        parse_state: ParseState::Complete,
        counts: Some(CaseCounts {
            total,
            passed,
            failed,
            skipped,
        }),
        errored_count: 0,
        cases,
        packages: pkg_outcomes,
        has_package_failure,
        diagnostic: None,
        report_sha256,
    }
}

fn truncate_bounded(raw: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    append_bounded(&mut out, raw, max_bytes);
    out
}

fn ensure_package(
    packages: &mut Vec<PackageState>,
    pkg_index: &mut BTreeMap<String, usize>,
    pkg: &str,
) -> usize {
    if let Some(&idx) = pkg_index.get(pkg) {
        return idx;
    }
    let idx = packages.len();
    packages.push(PackageState {
        name: truncate_bounded(pkg, MAX_GO_IDENT_BYTES),
        outcome: None,
        build_failed: false,
    });
    pkg_index.insert(pkg.to_owned(), idx);
    idx
}

fn ensure_test(
    tests: &mut Vec<TestState>,
    test_index: &mut BTreeMap<(String, String), usize>,
    retained_case_bytes: &mut usize,
    pkg: &str,
    name: &str,
    new_run: bool,
) -> Option<usize> {
    let key = (pkg.to_owned(), name.to_owned());
    // go test -count=N réutilise le même nom à chaque exécution.
    if !new_run && let Some(&idx) = test_index.get(&key) {
        return Some(idx);
    }
    if tests.len() >= MAX_PARSED_CASES {
        return None;
    }
    let bounded_pkg = truncate_bounded(pkg, MAX_GO_IDENT_BYTES);
    let bounded_name = truncate_bounded(name, MAX_GO_IDENT_BYTES);
    let footprint = std::mem::size_of::<TestState>()
        .saturating_add(bounded_pkg.len())
        .saturating_add(bounded_name.len());
    let next_bytes = retained_case_bytes.saturating_add(footprint);
    if next_bytes > MAX_GO_RETAINED_CASE_BYTES {
        return None;
    }
    *retained_case_bytes = next_bytes;
    let idx = tests.len();
    tests.push(TestState {
        package: bounded_pkg,
        name: bounded_name,
        outcome: None,
        output: String::new(),
    });
    test_index.insert(key, idx);
    Some(idx)
}

fn set_test_outcome(entry: &mut TestState, outcome: TestCaseOutcome) -> Result<(), &'static str> {
    match entry.outcome {
        None => {
            entry.outcome = Some(outcome);
            Ok(())
        }
        Some(prev) if prev == outcome => Ok(()),
        Some(_) => Err("résultats contradictoires pour le même test go"),
    }
}

fn set_package_outcome(
    entry: &mut PackageState,
    outcome: PackageOutcome,
) -> Result<(), &'static str> {
    match entry.outcome {
        None => {
            entry.outcome = Some(outcome);
            Ok(())
        }
        Some(prev) if prev == outcome => Ok(()),
        Some(_) => Err("résultats contradictoires pour le même paquet go"),
    }
}

fn append_bounded(target: &mut String, extra: &str, max_bytes: usize) {
    if target.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes.saturating_sub(target.len());
    if extra.len() <= remaining {
        target.push_str(extra);
        return;
    }
    let mut end = remaining;
    while end > 0 && !extra.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(slice) = extra.get(..end) {
        target.push_str(slice);
    }
}

fn bad_report(
    report_sha256: Sha256Digest,
    parse_state: ParseState,
    message: &str,
) -> ParsedTestReport {
    ParsedTestReport {
        parser_id: String::from("parser.go-test-json"),
        parser_version: 1,
        parse_state,
        counts: None,
        errored_count: 0,
        cases: Vec::new(),
        packages: Vec::new(),
        has_package_failure: false,
        diagnostic: Some(message.to_owned()),
        report_sha256,
    }
}
