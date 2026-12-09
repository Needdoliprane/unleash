// SPDX-License-Identifier: Apache-2.0
//! Parseur borné et sûr (zéro `unsafe`, zéro XXE/DOCTYPE) pour les rapports `parser.junit-xml` v1.

use unleash_domain::Sha256Digest;

use super::{
    CaseCounts, MAX_PARSED_CASES, MAX_TEST_OUTPUT_BYTES, ParseState, ParsedTestCase,
    ParsedTestReport, TestCaseOutcome,
};

/// Profondeur XML maximale autorisée.
pub const MAX_JUNIT_XML_DEPTH: usize = 64;
/// Nombre maximal d'éléments XML dans un rapport `JUnit`.
pub const MAX_JUNIT_XML_ELEMENTS: usize = 200_000;
/// Nombre maximal d'attributs par balise XML.
pub const MAX_JUNIT_ATTRS_PER_TAG: usize = 64;
/// Longueur maximale conservée pour le nom d'une suite, classe ou cas de test.
const MAX_CASE_IDENTIFIER_BYTES: usize = 512;
/// Longueur maximale conservée pour un message d'échec ou d'erreur.
const MAX_FAILURE_MESSAGE_BYTES: usize = 4096;
/// Budget mémoire maximal des cas conservés en mémoire (16 Mio).
const MAX_RETAINED_CASE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
struct DeclaredSuiteSummary {
    tests: Option<u32>,
    failures: Option<u32>,
    errors: Option<u32>,
    skipped: Option<u32>,
}

#[derive(Default)]
struct SuiteAccumulator {
    name: Option<String>,
    declared: DeclaredSuiteSummary,
    total: u32,
    failures: u32,
    errors: u32,
    skipped: u32,
}

struct ActiveTestCase {
    suite: Option<String>,
    classname: Option<String>,
    name: String,
    outcome: TestCaseOutcome,
    message: Option<String>,
    depth: usize,
}

enum OpenTag {
    TestSuites(DeclaredSuiteSummary),
    TestSuite(SuiteAccumulator),
    TestCase,
    FailureLike {
        is_error: bool,
        attr_msg: Option<String>,
        body: String,
    },
    Skipped,
    Other,
}

/// Parse un rapport `JUnit` XML en respectant les bornes de taille, profondeur et sécurité XXE.
pub fn parse_junit_xml(bytes: &[u8]) -> ParsedTestReport {
    let report_sha256 = Sha256Digest::from_bytes(bytes);
    if bytes.len() > MAX_TEST_OUTPUT_BYTES {
        return fail_report(
            report_sha256,
            ParseState::Unavailable,
            "rapport JUnit XML dépasse la limite de 4 Mio",
        );
    }
    if bytes.contains(&0) {
        return fail_report(
            report_sha256,
            ParseState::Unavailable,
            "octet NUL interdit dans un rapport JUnit XML",
        );
    }
    let Ok(mut text) = std::str::from_utf8(bytes) else {
        return fail_report(
            report_sha256,
            ParseState::Unavailable,
            "rapport JUnit XML non UTF-8",
        );
    };
    if let Some(stripped) = text.strip_prefix('\u{FEFF}') {
        text = stripped;
    }

    match run_parser(text, report_sha256) {
        Ok(report) => report,
        Err((state, msg)) => fail_report(report_sha256, state, &msg),
    }
}

fn fail_report(
    report_sha256: Sha256Digest,
    parse_state: ParseState,
    message: &str,
) -> ParsedTestReport {
    ParsedTestReport {
        parser_id: String::from("parser.junit-xml"),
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

struct XmlCursor<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlCursor<'a> {
    const fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn skip_ws(&mut self) {
        let rest = self.rest();
        let skipped = rest.bytes().take_while(u8::is_ascii_whitespace).count();
        self.pos = self.pos.saturating_add(skipped);
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.rest().starts_with(pat)
    }

    fn advance(&mut self, len: usize) {
        self.pos = self.pos.saturating_add(len).min(self.src.len());
    }

    fn take_until(&mut self, needle: &str) -> Option<&'a str> {
        let rest = self.rest();
        let idx = rest.find(needle)?;
        let out = rest.get(..idx)?;
        self.pos = self.pos.saturating_add(idx + needle.len());
        Some(out)
    }
}

#[derive(Default)]
struct JunitParserState {
    stack: Vec<(String, OpenTag)>,
    active_case: Option<ActiveTestCase>,
    cases: Vec<ParsedTestCase>,
    retained_case_bytes: usize,
    element_count: usize,
    root_seen: bool,
    root_closed: bool,
    total_passed: u32,
    total_failed: u32,
    total_errored: u32,
    total_skipped: u32,
    root_summary: Option<DeclaredSuiteSummary>,
}

impl JunitParserState {
    fn step_token(&mut self, cursor: &mut XmlCursor<'_>) -> Result<(), (ParseState, String)> {
        if !cursor.starts_with("<") {
            return self.consume_text(cursor);
        }
        if cursor.starts_with("<!--") {
            cursor.advance(4);
            let _ = cursor
                .take_until("-->")
                .ok_or_else(|| unavailable("commentaire XML non fermé"))?;
            return Ok(());
        }
        if cursor.starts_with("<![CDATA[") {
            if !self.root_seen || self.root_closed {
                return Err(unavailable("section CDATA hors élément racine XML"));
            }
            cursor.advance(9);
            let cdata = cursor
                .take_until("]]>")
                .ok_or_else(|| unavailable("section CDATA non fermée"))?;
            append_active_failure_text(&mut self.stack, cdata);
            return Ok(());
        }
        if cursor.starts_with("<!") {
            return Err(unavailable(
                "déclaration DOCTYPE/ENTITY/DTD strictement interdite",
            ));
        }
        if cursor.starts_with("<?") {
            return Err(unavailable(
                "instruction de traitement XML non autorisée dans le corps",
            ));
        }
        if cursor.starts_with("</") {
            return self.consume_close_tag(cursor);
        }
        self.consume_open_tag(cursor)
    }

    fn consume_text(&mut self, cursor: &mut XmlCursor<'_>) -> Result<(), (ParseState, String)> {
        let chunk = if let Some(idx) = cursor.rest().find('<') {
            let s = cursor.rest().get(..idx).unwrap_or("");
            cursor.advance(idx);
            s
        } else {
            let s = cursor.rest();
            cursor.pos = cursor.src.len();
            s
        };
        if self.root_closed || !self.root_seen {
            if !chunk.trim().is_empty() {
                return Err(unavailable("contenu texte hors élément racine XML"));
            }
            return Ok(());
        }
        let decoded = unescape_xml(chunk)?;
        append_active_failure_text(&mut self.stack, &decoded);
        Ok(())
    }

    fn consume_close_tag(
        &mut self,
        cursor: &mut XmlCursor<'_>,
    ) -> Result<(), (ParseState, String)> {
        cursor.advance(2);
        let raw_name = read_close_tag_name(cursor)?;
        let (expected_name, tag) = self
            .stack
            .pop()
            .ok_or_else(|| incomplete("balise fermante sans ouverture correspondante"))?;
        if raw_name != expected_name {
            return Err(incomplete(&format!(
                "balise fermante </{raw_name}> ne correspond pas à <{expected_name}>"
            )));
        }
        self.handle_close_tag(tag)?;
        if self.stack.is_empty() {
            self.root_closed = true;
        }
        Ok(())
    }

    fn consume_open_tag(&mut self, cursor: &mut XmlCursor<'_>) -> Result<(), (ParseState, String)> {
        if self.root_closed {
            return Err(unavailable(
                "contenu supplémentaire après la fermeture racine",
            ));
        }
        self.element_count = self.element_count.saturating_add(1);
        if self.element_count > MAX_JUNIT_XML_ELEMENTS {
            return Err(unavailable("nombre maximal d'éléments XML dépassé"));
        }
        if self.stack.len() >= MAX_JUNIT_XML_DEPTH {
            return Err(unavailable("profondeur XML maximale dépassée (64)"));
        }

        cursor.advance(1);
        let (tag_name, attrs, self_closing) = read_open_tag(cursor)?;
        if !self.root_seen {
            self.root_seen = true;
            if tag_name != "testsuites" && tag_name != "testsuite" {
                return Err(unavailable(
                    "élément racine JUnit attendu : <testsuites> ou <testsuite>",
                ));
            }
        }
        let open_tag = build_open_tag(
            &tag_name,
            &attrs,
            self.stack.len(),
            &self.stack,
            &mut self.active_case,
        )?;
        if self_closing {
            self.handle_close_tag(open_tag)?;
            if self.stack.is_empty() {
                self.root_closed = true;
            }
        } else {
            self.stack.push((tag_name, open_tag));
        }
        Ok(())
    }

    fn finish(self, report_sha256: Sha256Digest) -> Result<ParsedTestReport, (ParseState, String)> {
        if !self.root_seen || !self.root_closed || !self.stack.is_empty() {
            return Err(incomplete("rapport JUnit XML tronqué ou balise non fermée"));
        }
        let total = self
            .total_passed
            .saturating_add(self.total_failed)
            .saturating_add(self.total_errored)
            .saturating_add(self.total_skipped);
        if let Some(summary) = self.root_summary {
            check_summary_matches(
                summary,
                total,
                self.total_failed,
                self.total_errored,
                self.total_skipped,
                "testsuites",
            )?;
        }
        let combined_failed = self.total_failed.saturating_add(self.total_errored);
        Ok(ParsedTestReport {
            parser_id: String::from("parser.junit-xml"),
            parser_version: 1,
            parse_state: ParseState::Complete,
            counts: Some(CaseCounts {
                total,
                passed: self.total_passed,
                failed: combined_failed,
                skipped: self.total_skipped,
            }),
            errored_count: self.total_errored,
            cases: self.cases,
            packages: Vec::new(),
            has_package_failure: false,
            diagnostic: None,
            report_sha256,
        })
    }

    fn handle_close_tag(&mut self, tag: OpenTag) -> Result<(), (ParseState, String)> {
        let depth = self.stack.len();
        match tag {
            OpenTag::TestSuites(summary) => {
                self.root_summary = Some(summary);
            }
            OpenTag::TestSuite(acc) => {
                check_summary_matches(
                    acc.declared,
                    acc.total,
                    acc.failures,
                    acc.errors,
                    acc.skipped,
                    acc.name.as_deref().unwrap_or("testsuite"),
                )?;
                if let Some(parent_suite) = self.stack.iter_mut().rev().find_map(|(_, t)| match t {
                    OpenTag::TestSuite(parent) => Some(parent),
                    _ => None,
                }) {
                    parent_suite.total = parent_suite.total.saturating_add(acc.total);
                    parent_suite.failures = parent_suite.failures.saturating_add(acc.failures);
                    parent_suite.errors = parent_suite.errors.saturating_add(acc.errors);
                    parent_suite.skipped = parent_suite.skipped.saturating_add(acc.skipped);
                }
            }
            OpenTag::TestCase => self.finish_active_case(depth)?,
            OpenTag::FailureLike {
                is_error,
                attr_msg,
                body,
            } => {
                if let Some(case) = self.active_case.as_mut() {
                    if is_error {
                        case.outcome = TestCaseOutcome::Errored;
                    } else if case.outcome != TestCaseOutcome::Errored {
                        case.outcome = TestCaseOutcome::Failed;
                    }
                    let combined = match (attr_msg, body.trim()) {
                        (Some(a), b) if !b.is_empty() && !a.is_empty() => format!("{a}: {b}"),
                        (Some(a), _) if !a.is_empty() => a,
                        (_, b) if !b.is_empty() => b.to_owned(),
                        _ => String::new(),
                    };
                    if !combined.is_empty() && case.message.is_none() {
                        let mut bounded = String::new();
                        append_bounded(&mut bounded, &combined, MAX_FAILURE_MESSAGE_BYTES);
                        case.message = Some(bounded);
                    }
                }
            }
            OpenTag::Skipped | OpenTag::Other => {}
        }
        Ok(())
    }

    fn finish_active_case(&mut self, depth: usize) -> Result<(), (ParseState, String)> {
        let finished = self
            .active_case
            .take()
            .filter(|c| c.depth == depth)
            .ok_or_else(|| incomplete("état de <testcase> incohérent à la fermeture"))?;
        match finished.outcome {
            TestCaseOutcome::Passed => self.total_passed = self.total_passed.saturating_add(1),
            TestCaseOutcome::Failed => self.total_failed = self.total_failed.saturating_add(1),
            TestCaseOutcome::Errored => self.total_errored = self.total_errored.saturating_add(1),
            TestCaseOutcome::Skipped => self.total_skipped = self.total_skipped.saturating_add(1),
        }
        if let Some(parent_suite) = self.stack.iter_mut().rev().find_map(|(_, t)| match t {
            OpenTag::TestSuite(acc) => Some(acc),
            _ => None,
        }) {
            parent_suite.total = parent_suite.total.saturating_add(1);
            match finished.outcome {
                TestCaseOutcome::Failed => {
                    parent_suite.failures = parent_suite.failures.saturating_add(1);
                }
                TestCaseOutcome::Errored => {
                    parent_suite.errors = parent_suite.errors.saturating_add(1);
                }
                TestCaseOutcome::Skipped => {
                    parent_suite.skipped = parent_suite.skipped.saturating_add(1);
                }
                TestCaseOutcome::Passed => {}
            }
        }
        if self.cases.len() >= MAX_PARSED_CASES {
            return Err(unavailable("nombre maximal de cas JUnit dépassé"));
        }
        let case_bytes = std::mem::size_of::<ParsedTestCase>()
            .saturating_add(finished.suite.as_ref().map_or(0, String::len))
            .saturating_add(finished.classname.as_ref().map_or(0, String::len))
            .saturating_add(finished.name.len())
            .saturating_add(finished.message.as_ref().map_or(0, String::len));
        let next_bytes = self.retained_case_bytes.saturating_add(case_bytes);
        if next_bytes > MAX_RETAINED_CASE_BYTES {
            return Err(unavailable("budget mémoire des cas JUnit dépassé (16 Mio)"));
        }
        self.retained_case_bytes = next_bytes;
        self.cases.push(ParsedTestCase {
            suite: finished.suite,
            classname: finished.classname,
            name: finished.name,
            outcome: finished.outcome,
            message: finished.message,
        });
        Ok(())
    }
}

fn run_parser(
    text: &str,
    report_sha256: Sha256Digest,
) -> Result<ParsedTestReport, (ParseState, String)> {
    let mut cursor = XmlCursor::new(text);
    cursor.skip_ws();
    if let Some(after) = cursor.rest().strip_prefix("<?xml") {
        if !after.starts_with(|c: char| c.is_ascii_whitespace()) && !after.starts_with("?>") {
            return Err(unavailable("instruction de traitement XML non autorisée"));
        }
        let decl = cursor
            .take_until("?>")
            .ok_or_else(|| unavailable("déclaration XML non fermée"))?;
        if decl.contains("<!") || decl.get(5..).is_some_and(|rest| rest.contains("<?")) {
            return Err(unavailable("déclaration DTD interdite dans <?xml?>"));
        }
        cursor.skip_ws();
    }

    skip_leading_comments(&mut cursor)?;
    if cursor.rest().is_empty() {
        return Err(incomplete("rapport JUnit XML vide"));
    }

    let mut state = JunitParserState::default();
    while !cursor.rest().is_empty() {
        state.step_token(&mut cursor)?;
    }
    state.finish(report_sha256)
}

fn skip_leading_comments(cursor: &mut XmlCursor<'_>) -> Result<(), (ParseState, String)> {
    loop {
        cursor.skip_ws();
        if cursor.starts_with("<!--") {
            cursor.advance(4);
            let _ = cursor
                .take_until("-->")
                .ok_or_else(|| unavailable("commentaire XML non fermé"))?;
        } else {
            return Ok(());
        }
    }
}

fn append_active_failure_text(stack: &mut [(String, OpenTag)], text: &str) {
    if let Some((_, OpenTag::FailureLike { body, .. })) = stack.last_mut() {
        append_bounded(body, text, MAX_FAILURE_MESSAGE_BYTES);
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

fn truncate_bounded(raw: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    append_bounded(&mut out, raw, max_bytes);
    out
}

fn build_open_tag(
    tag_name: &str,
    attrs: &[(String, String)],
    depth: usize,
    stack: &[(String, OpenTag)],
    active_case: &mut Option<ActiveTestCase>,
) -> Result<OpenTag, (ParseState, String)> {
    match tag_name {
        "testsuites" => {
            if !stack.is_empty() || active_case.is_some() {
                return Err(unavailable("<testsuites> imbriqué interdit"));
            }
            Ok(OpenTag::TestSuites(parse_declared_summary(attrs)?))
        }
        "testsuite" => {
            if active_case.is_some() {
                return Err(unavailable("<testsuite> interdit dans un <testcase>"));
            }
            let declared = parse_declared_summary(attrs)?;
            let name =
                find_attr(attrs, "name").map(|s| truncate_bounded(s, MAX_CASE_IDENTIFIER_BYTES));
            Ok(OpenTag::TestSuite(SuiteAccumulator {
                name,
                declared,
                ..SuiteAccumulator::default()
            }))
        }
        "testcase" => {
            if active_case.is_some() {
                return Err(unavailable("<testcase> imbriqué interdit"));
            }
            let raw_name = find_attr(attrs, "name")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| unavailable("attribut name requis sur <testcase>"))?;
            let name = truncate_bounded(raw_name, MAX_CASE_IDENTIFIER_BYTES);
            let classname = find_attr(attrs, "classname")
                .map(|s| truncate_bounded(s, MAX_CASE_IDENTIFIER_BYTES));
            let suite = stack.iter().rev().find_map(|(_, t)| match t {
                OpenTag::TestSuite(acc) => acc.name.clone(),
                _ => None,
            });
            *active_case = Some(ActiveTestCase {
                suite,
                classname,
                name,
                outcome: TestCaseOutcome::Passed,
                message: None,
                depth,
            });
            Ok(OpenTag::TestCase)
        }
        "failure" | "error" => {
            let is_error = tag_name == "error";
            let attr_msg =
                find_attr(attrs, "message").map(|s| truncate_bounded(s, MAX_FAILURE_MESSAGE_BYTES));
            Ok(OpenTag::FailureLike {
                is_error,
                attr_msg,
                body: String::new(),
            })
        }
        "skipped" => {
            if let Some(case) = active_case.as_mut()
                && case.outcome == TestCaseOutcome::Passed
            {
                case.outcome = TestCaseOutcome::Skipped;
                if let Some(msg) = find_attr(attrs, "message")
                    && case.message.is_none()
                {
                    let mut m = String::new();
                    append_bounded(&mut m, msg, MAX_FAILURE_MESSAGE_BYTES);
                    case.message = Some(m);
                }
            }
            Ok(OpenTag::Skipped)
        }
        _ => Ok(OpenTag::Other),
    }
}

fn check_summary_matches(
    declared: DeclaredSuiteSummary,
    actual_total: u32,
    actual_failures: u32,
    actual_errors: u32,
    actual_skipped: u32,
    label: &str,
) -> Result<(), (ParseState, String)> {
    if let Some(t) = declared.tests
        && t != actual_total
    {
        return Err(incomplete(&format!(
            "{label}: tests déclarés ({t}) différent du nombre réel ({actual_total})"
        )));
    }
    if let Some(f) = declared.failures
        && f != actual_failures
    {
        return Err(incomplete(&format!(
            "{label}: failures déclarés ({f}) différent du nombre réel ({actual_failures})"
        )));
    }
    if let Some(e) = declared.errors
        && e != actual_errors
    {
        return Err(incomplete(&format!(
            "{label}: errors déclarés ({e}) différent du nombre réel ({actual_errors})"
        )));
    }
    if let Some(s) = declared.skipped
        && s != actual_skipped
    {
        return Err(incomplete(&format!(
            "{label}: skipped déclarés ({s}) différent du nombre réel ({actual_skipped})"
        )));
    }
    Ok(())
}

fn parse_declared_summary(
    attrs: &[(String, String)],
) -> Result<DeclaredSuiteSummary, (ParseState, String)> {
    Ok(DeclaredSuiteSummary {
        tests: parse_opt_u32_attr(attrs, "tests")?,
        failures: parse_opt_u32_attr(attrs, "failures")?,
        errors: parse_opt_u32_attr(attrs, "errors")?,
        skipped: parse_opt_u32_attr(attrs, "skipped")?,
    })
}

fn parse_opt_u32_attr(
    attrs: &[(String, String)],
    name: &str,
) -> Result<Option<u32>, (ParseState, String)> {
    let Some(raw) = find_attr(attrs, name) else {
        return Ok(None);
    };
    let parsed = raw
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&v| v <= 1_000_000)
        .ok_or_else(|| unavailable(&format!("attribut entier invalide {name}={raw}")))?;
    Ok(Some(parsed))
}

fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn read_close_tag_name(cursor: &mut XmlCursor<'_>) -> Result<String, (ParseState, String)> {
    let name = read_xml_name(cursor)?;
    cursor.skip_ws();
    if !cursor.starts_with(">") {
        return Err(unavailable("balise fermante mal formée"));
    }
    cursor.advance(1);
    Ok(name)
}

#[expect(
    clippy::type_complexity,
    reason = "Tuple interne de lecture d'une balise ouvrante XML (nom, attributs, auto-fermante)"
)]
fn read_open_tag(
    cursor: &mut XmlCursor<'_>,
) -> Result<(String, Vec<(String, String)>, bool), (ParseState, String)> {
    let name = read_xml_name(cursor)?;
    let mut attrs: Vec<(String, String)> = Vec::new();
    loop {
        cursor.skip_ws();
        if cursor.starts_with("/>") {
            cursor.advance(2);
            return Ok((name, attrs, true));
        }
        if cursor.starts_with(">") {
            cursor.advance(1);
            return Ok((name, attrs, false));
        }
        if attrs.len() >= MAX_JUNIT_ATTRS_PER_TAG {
            return Err(unavailable("nombre maximal d'attributs XML dépassé"));
        }
        let attr_name = read_xml_name(cursor)?;
        if attrs.iter().any(|(existing, _)| existing == &attr_name) {
            return Err(unavailable(&format!("attribut XML dupliqué : {attr_name}")));
        }
        cursor.skip_ws();
        if !cursor.starts_with("=") {
            return Err(unavailable("signe '=' manquant dans attribut XML"));
        }
        cursor.advance(1);
        cursor.skip_ws();
        let raw_val = read_attr_value(cursor)?;
        let val = unescape_xml(raw_val)?;
        attrs.push((attr_name, val));
    }
}

fn read_xml_name(cursor: &mut XmlCursor<'_>) -> Result<String, (ParseState, String)> {
    let rest = cursor.rest();
    let len = rest
        .bytes()
        .take_while(|&b| {
            !b.is_ascii_whitespace() && !matches!(b, b'>' | b'/' | b'=' | b'<' | b'"' | b'\'')
        })
        .count();
    if len == 0 {
        return Err(unavailable("nom d'élément ou d'attribut XML manquant"));
    }
    let name = rest.get(..len).unwrap_or("").to_owned();
    cursor.advance(len);
    Ok(name)
}

fn read_attr_value<'a>(cursor: &mut XmlCursor<'a>) -> Result<&'a str, (ParseState, String)> {
    let quote = if cursor.starts_with("\"") {
        "\""
    } else if cursor.starts_with("'") {
        "'"
    } else {
        return Err(unavailable("guillemet manquant sur valeur d'attribut XML"));
    };
    cursor.advance(1);
    let val = cursor
        .take_until(quote)
        .ok_or_else(|| incomplete("valeur d'attribut XML non fermée"))?;
    if val.contains('<') {
        return Err(unavailable("caractère '<' interdit dans un attribut XML"));
    }
    Ok(val)
}

fn unescape_xml(raw: &str) -> Result<String, (ParseState, String)> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        if let Some(prefix) = rest.get(..amp_idx) {
            out.push_str(prefix);
        }
        let after_amp = rest.get(amp_idx + 1..).unwrap_or("");
        let Some(semi_idx) = after_amp.find(';') else {
            return Err(unavailable("entité XML non terminée"));
        };
        let entity = after_amp.get(..semi_idx).unwrap_or("");
        let ch = decode_predefined_entity(entity)?;
        out.push(ch);
        rest = after_amp.get(semi_idx + 1..).unwrap_or("");
    }
    out.push_str(rest);
    Ok(out)
}

fn decode_predefined_entity(entity: &str) -> Result<char, (ParseState, String)> {
    match entity {
        "lt" => Ok('<'),
        "gt" => Ok('>'),
        "amp" => Ok('&'),
        "apos" => Ok('\''),
        "quot" => Ok('"'),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let hex = entity.get(2..).unwrap_or("");
            let code = u32::from_str_radix(hex, 16)
                .ok()
                .filter(|&c| c != 0)
                .and_then(char::from_u32)
                .ok_or_else(|| unavailable("référence de caractère hexadécimale XML invalide"))?;
            Ok(code)
        }
        _ if entity.starts_with('#') => {
            let dec = entity.get(1..).unwrap_or("");
            let code = dec
                .parse::<u32>()
                .ok()
                .filter(|&c| c != 0)
                .and_then(char::from_u32)
                .ok_or_else(|| unavailable("référence de caractère décimale XML invalide"))?;
            Ok(code)
        }
        _ => Err(unavailable(&format!(
            "entité XML personnalisée interdite : &{entity};"
        ))),
    }
}

fn unavailable(msg: &str) -> (ParseState, String) {
    (ParseState::Unavailable, msg.to_owned())
}

fn incomplete(msg: &str) -> (ParseState, String) {
    (ParseState::Incomplete, msg.to_owned())
}
