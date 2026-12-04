#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Preuves ``EV`` d'un jalon, lues dans des journaux d'exécution réels (bibliothèque standard seule).

AVERTISSEMENT (A06-015) : Cet outil historique du jalon M2 est remplacé, pour la qualification V1
complète, par la réconciliation clause par clause de ``qualification/evidence/EV-*.json`` contre
``.claude/features/*/tests.md`` et ``acceptance.md``. Il ne doit jamais promouvoir une ligne à
``passed`` sur la seule présence d'un témoin ``ok`` sans vérification explicite de toutes ses
clauses.

Le générateur ne lance aucun test et n'appelle ni cargo ni Docker. Il lit des journaux déjà
produits, rattache chaque test à une ligne ``T-…`` du dossier par la seule convention de nommage,
puis écrit un fichier ``EV-<T>.json`` par ligne de test des features demandées et un rapport
latéral. Il n'invente rien : un test absent des journaux ne compte pas, un test ignoré n'est pas
un succès, un échec dans un journal l'emporte sur les réussites des autres journaux.

Deux conventions sont reconnues :

* le dernier segment du nom du test commence par ``t_f003_005_`` (tolérances : ``t-f003-005``,
  ``T_F003_005``, préfixe ``test_``) ;
* la cible de test est un fichier ``tests/t_f003_005_<libre>.rs`` : tous ses tests se rattachent
  à la ligne. En cas de divergence, le nom du test l'emporte et l'anomalie est signalée.

Tout autre test d'une feature demandée est listé dans le rapport latéral sous
« rattachement proposé », sans être compté.

Statut d'une ligne :

* ``passed`` : au moins un témoin rattaché est ``ok``, aucun n'est ``FAILED`` ni ``ignored``, ET
  des notes de couverture rédigées sur le commit exact attestent explicitement l'ensemble des
  clauses du contrat (``full_clauses_verified = true``, liste ``gaps`` et portes externes vides) ;
* ``partial`` : au moins un témoin rattaché est ``ok`` et aucun n'est ``FAILED``, mais des clauses
  restent ouvertes, des témoins demeurent ``ignored``, une porte externe s'applique ou la
  couverture complète des clauses sur ``--sha`` n'est pas attestée ;
* ``failed`` : un témoin rattaché est ``FAILED`` dans un des journaux ;
* ``not_run`` : aucun témoin rattaché, ou tous ignorés ou absents des journaux.

Usage :

    python3 -B tools/qualification/gen_m2_evidence.py --sha <commit contrôlé> \\
        --campaign-log <journal de campagne> --fixture-log <journal de l'étape fixture> \\
        [--ci-summary <résumé de CI>] [--ci-job-log <identifiant de job>=<journal>]... \\
        --out <répertoire des preuves> [--side-report <rapport latéral>] [--observed-at <UTC>]

Mêmes entrées, même sortie : ordres triés et horodatage donné par ``--observed-at`` (sans lui,
l'heure courante, avec un avertissement). Deux fichiers rédigés à la main sont lus à côté du
script quand ils existent (``--notes``, ``--attachments``) : les notes de couverture de chaque
ligne, et des rattachements proposés pour des tests hors convention.
"""

import argparse
import datetime
import hashlib
import json
import re
import subprocess
import sys
from collections import OrderedDict, defaultdict
from concurrent import futures
from pathlib import Path

TS_PREFIX = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z ")
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
RUNNING = re.compile(r"^\s*Running (.+?) \((\S+)\)\s*$")
DOCTESTS = re.compile(r"^\s*Doc-tests (\S+)\s*$")
RUNNING_N = re.compile(r"^running (\d+) tests?$")
TEST_LINE = re.compile(r"^test (.+?) \.\.\. (ok|FAILED|ignored)(?:, (.*))?$")
RESULT = re.compile(
    r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; "
    r"(\d+) filtered out; finished in ([\d.]+)s")
PANIC = re.compile(r"^thread '[^']+'(?: \(\d+\))? panicked at (.+?):$")
SOURCE = re.compile(r"^source (\S+) commit=([0-9a-f]{40})(?:\s.*)?$")
SECTION = re.compile(r"^=== (\S+)$")
CODES = re.compile(r"^CODES (.*)$")
TERMINAL = re.compile(r"^__UNLEASH_BENCH_TERMINAL__ (\S+) (-?\d+)\s*$")
CI_GROUP = re.compile(r"^##\[group\]Run (.*)$")
CI_ERROR = re.compile(r"^##\[error\](.*)$")
CI_IMAGE = re.compile(r"^Image: (\S+)$")
CI_VERSION = re.compile(r"^Version: (\S+)$")
CI_TOOLCHAIN = re.compile(r"(\d+\.\d+\.\d+-[a-z0-9_]+-(?:unknown|apple)-[a-z0-9_-]+)")
CONVENTION = re.compile(r"^(?:test_)?t[-_]f(\d{3})[-_](\d{3})(?![0-9])", re.IGNORECASE)
CONVENTION_ANY = re.compile(r"(?<![a-z0-9])t[-_]f(\d{3})[-_](\d{3})(?![0-9])", re.IGNORECASE)
FEATURE_PREFIX = re.compile(r"^(?:test_)?t[-_]f(\d{3})(?![0-9])", re.IGNORECASE)
T_MARKER = re.compile(r"(?<![A-Z0-9])T[-_]F(\d{3})[-_](\d{3})(?![0-9])", re.IGNORECASE)
DOCTEST_NAME = re.compile(r"^(.*?) \(line \d+\)(?: - [a-z ]+)?$")
INSTANT = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")

# Crates dont tous les tests appartiennent à une feature du jalon : sert au rapport latéral seul.
FEATURE_CRATES = {
    "unleash-model-router": "F012",
    "unleash-scheduler": "F003",
    "unleash-process-host": "F011",
    "unleash-agent-worker": "F003",
}
# Fichiers de test, dans une crate mixte, propres à une feature du jalon : rapport latéral seul.
FEATURE_FILES = {
    "crates/unleash-daemon/tests/e2e_m2_terminal_recovery.rs": "F011",
}
# Chemins dont un écart entre le commit contrôlé et celui de la CI peut changer les tests.
RUST_TREE_PATHS = ("crates", "Cargo.toml", "Cargo.lock")

EVIDENCE_KEYS = ("evidence_id", "test_id", "requirement_id", "commit", "command", "environment",
                 "result", "observed_at", "artifacts", "limits")
BENCH = "banc"


class InputError(Exception):
    """Entrée absente, illisible ou incohérente : le générateur refuse de produire."""


# --------------------------------------------------------------------------- journaux


def clean_lines(text):
    """Lignes du journal, sans horodatage ni séquence ANSI des journaux de CI."""
    return [ANSI.sub("", TS_PREFIX.sub("", line)) for line in text.split("\n")]


def last_segment(name):
    return name.split("::")[-1]


def test_id_from(label):
    """``('F003', '005')`` si le libellé commence par la convention, sinon ``None``."""
    match = CONVENTION.match(label)
    return ("F" + match.group(1), match.group(2)) if match else None


def feature_from(label):
    """``'F003'`` si le libellé porte le préfixe d'une feature sans numéro de ligne, sinon ``None``."""
    match = FEATURE_PREFIX.match(label)
    return "F" + match.group(1) if match else None


def target_file(target):
    """``t_f003_scheduler_sqlite.rs`` pour ``tests/t_f003_scheduler_sqlite.rs``, sinon ``None``."""
    return target.rsplit("/", 1)[-1] if target.startswith("tests/") else None


def binary_base(binary):
    """``unleash_daemon`` pour ``/cargo-target/debug/deps/unleash_daemon-e3e2e0798b62bd9f``."""
    return re.sub(r"-[0-9a-f]{16}$", "", binary.rsplit("/", 1)[-1])


def parse_blocks(lines):
    """Cibles et blocs de sortie d'un journal ``cargo test``, appariés par rang.

    Les lignes ``Running …`` viennent du flux d'erreur de cargo, les blocs
    ``running N tests … test result`` du flux standard des binaires de test ; l'ordre relatif des
    deux flux n'est pas garanti une fois fusionnés. Chaque binaire de test produit exactement un
    bloc : la n-ième cible correspond au n-ième bloc, à condition d'en compter autant.
    """
    headers, blocks, warnings = [], [], []
    block = None
    for index, line in enumerate(lines, 1):
        running, doctests = RUNNING.match(line), DOCTESTS.match(line)
        if running:
            headers.append({"kind": "integration" if running.group(1).startswith("tests/") else "unit",
                            "target": running.group(1), "binary": binary_base(running.group(2)), "index": index})
            continue
        if doctests:
            headers.append({"kind": "doc", "target": doctests.group(1), "binary": doctests.group(1), "index": index})
            continue
        count = RUNNING_N.match(line)
        if count:
            if block is not None:
                warnings.append("bloc sans ligne « test result » avant l'index %d" % index)
            block = {"index": index, "declared": int(count.group(1)), "tests": [], "raw": [], "result": None, "end": index}
            blocks.append(block)
            continue
        if block is None:
            continue
        block["raw"].append(line)
        block["end"] = index
        test = TEST_LINE.match(line)
        if test:
            block["tests"].append({"index": index, "name": test.group(1), "status": test.group(2),
                                   "reason": test.group(3) or ""})
            continue
        result = RESULT.match(line)
        if result:
            block["result"] = {"status": result.group(1), "passed": int(result.group(2)), "failed": int(result.group(3)),
                               "ignored": int(result.group(4)), "filtered": int(result.group(6)), "ok": result.group(1) == "ok"}
            block = None
    if block is not None:
        warnings.append("dernier bloc sans ligne « test result » (index %d)" % block["index"])
    pairs = []
    if len(headers) == len(blocks):
        pairs = [dict(header, block=item) for header, item in zip(headers, blocks)]
    else:
        warnings.append("%d cibles pour %d blocs : rattachement par position" % (len(headers), len(blocks)))
        for item in blocks:
            before = [header for header in headers if header["index"] < item["index"]]
            pairs.append(dict(before[-1] if before else {"kind": "?", "target": "?", "binary": "?", "index": 0}, block=item))
    out = []
    for pair in pairs:
        item = {key: value for key, value in pair.items() if key != "block"}
        item.update(pair["block"])
        out.append(item)
    return out, warnings


def ci_pass(group):
    """``'campaign'``, ``'fixture'`` ou ``None`` selon l'étape de CI annoncée par le journal."""
    if group.startswith("cargo test"):
        return "campaign"
    if "UNLEASH_LIVE_TESTS" in group:
        return "fixture"
    return None


def parse_test_log(text, label, path, kind, bench_pass=None):
    """Journal d'une passe de tests : cibles, tests, totaux et repères d'intégrité."""
    lines = clean_lines(text)
    ci = kind == "ci"
    log = {"label": label, "path": path, "kind": kind, "pass": bench_pass, "sha": None, "terminal": None,
           "codes": None, "sections": OrderedDict(), "groups": OrderedDict(), "errors": [],
           "environment": OrderedDict(), "warnings": [], "targets": [], "job_id": None}
    section = group = None
    after_image = False
    kept = []
    for number, line in enumerate(lines, 1):
        match = SOURCE.match(line)
        if match:
            log["sha"] = match.group(2)
        match = TERMINAL.match(line)
        if match:
            log["terminal"] = (match.group(1), int(match.group(2)))
        match = CODES.match(line)
        if match:
            log["codes"] = match.group(1)
        if ci:
            match = CI_GROUP.match(line)
            if match:
                group = match.group(1).strip()
                log["groups"][group] = {"line": number, "errors": [], "pass": ci_pass(group)}
                continue
            match = CI_ERROR.match(line)
            if match:
                log["errors"].append((number, group, match.group(1).strip()))
                if group is not None:
                    log["groups"][group]["errors"].append(match.group(1).strip())
            match = CI_IMAGE.match(line)
            if match and "image" not in log["environment"]:
                log["environment"]["image"] = match.group(1)
                after_image = True
            elif after_image:
                match = CI_VERSION.match(line)
                if match:
                    log["environment"]["image_version"] = match.group(1)
                after_image = False
            match = CI_TOOLCHAIN.search(line)
            if match and "toolchain" not in log["environment"]:
                log["environment"]["toolchain"] = match.group(1)
            if group is not None and log["groups"][group]["pass"] is None:
                if "UNLEASH_LIVE_TESTS" in line or ("cargo test" in line and "--ignored" in line):
                    log["groups"][group]["pass"] = "fixture"
            active = group is not None and log["groups"][group]["pass"] is not None
        else:
            match = SECTION.match(line)
            if match:
                section = match.group(1)
                log["sections"][section] = number
                continue
            active = section in (None, "test")
        if active:
            kept.append((number, line))
    pairs, warnings = parse_blocks([line for _, line in kept])
    numbers = [number for number, _ in kept]
    for item in pairs:
        for key in ("index", "end"):
            item[key] = numbers[item[key] - 1]
        for test in item["tests"]:
            test["index"] = numbers[test["index"] - 1]
        if ci:
            started = [name for name, data in log["groups"].items() if data["line"] <= item["index"]]
            item["group"] = started[-1] if started else None
            item["pass"] = log["groups"][item["group"]]["pass"] if item["group"] else None
        else:
            item["group"] = None
            item["pass"] = bench_pass
    log["targets"] = [item for item in pairs if item["pass"]]
    log["warnings"] = warnings
    return log


def suite_totals(targets):
    """Totaux des lignes « test result » d'une liste de cibles."""
    total = {"suites": 0, "passed": 0, "failed": 0, "ignored": 0, "filtered": 0, "failed_suites": 0}
    for item in targets:
        result = item["result"]
        if result is None:
            continue
        total["suites"] += 1
        for key in ("passed", "failed", "ignored", "filtered"):
            total[key] += result[key]
        total["failed_suites"] += 0 if result["ok"] else 1
    return total


def failure_detail(target, name):
    """Message d'un test en échec, lu dans la sortie capturée de sa cible."""
    detail, inside = [], False
    for line in target["raw"]:
        if line.startswith("---- %s stdout ----" % name) or line.startswith("---- %s stderr ----" % name):
            inside = True
            continue
        if not inside:
            continue
        if line.startswith("---- ") or line.strip() == "failures:":
            break
        detail.append(line.strip())
    panic = next((PANIC.match(line) for line in detail if PANIC.match(line)), None)
    rest = [line for line in detail if line and not line.startswith("thread '") and not line.startswith("note:")
            and not line.startswith("[unleash-testkit]")]
    if panic:
        return "paniqué dans %s : %s" % (panic.group(1), rest[0] if rest else "message non relevé")
    if rest:
        return rest[0]
    return "sortie du test non relevée dans le journal"


# --------------------------------------------------------------------------- dépôt


class Repo:
    """Lectures Git au commit contrôlé (aucune écriture)."""

    def __init__(self, root):
        self.root = str(root)
        self.sha = None
        self._files = None
        self._crates = None
        self._blobs = {}
        self._fn_index = None
        self._marker_index = None

    def git(self, *args, check=True):
        result = subprocess.run(["git", "-C", self.root] + list(args), capture_output=True)
        if check and result.returncode != 0:
            raise InputError("git %s : %s" % (args[0], result.stderr.decode("utf-8", errors="replace").strip()))
        return result.stdout.decode("utf-8", errors="replace")

    def rev_parse(self, revision):
        value = self.git("rev-parse", "--verify", "--quiet", revision + "^{commit}").strip()
        if not re.fullmatch(r"[0-9a-f]{40}", value):
            raise InputError("révision inconnue dans ce dépôt : %s" % revision)
        return value

    def show(self, path):
        if path not in self._blobs:
            self.show_many([path])
        return self._blobs[path]

    def _read_chunk(self, paths):
        """Contenus d'un lot de fichiers en un appel ``git cat-file --batch`` ; absent vaut ``None``."""
        payload = "".join("%s:%s\n" % (self.sha, path) for path in paths).encode("utf-8")
        result = subprocess.run(["git", "-C", self.root, "cat-file", "--batch"], input=payload, capture_output=True)
        if result.returncode != 0:
            raise InputError("git cat-file : %s" % result.stderr.decode("utf-8", errors="replace").strip())
        data, cursor, out = result.stdout, 0, {}
        for path in paths:
            end = data.index(b"\n", cursor)
            header = data[cursor:end].decode("utf-8", errors="replace").split()
            if header[-1] == "missing":
                out[path], cursor = None, end + 1
                continue
            size = int(header[2])
            out[path] = data[end + 1:end + 1 + size].decode("utf-8", errors="replace")
            cursor = end + 1 + size + 1
        return out

    def show_many(self, paths):
        """Charge plusieurs fichiers du commit contrôlé ; lots lus en parallèle (partage réseau lent)."""
        wanted = sorted({path for path in paths if path not in self._blobs})
        chunks = [wanted[start:start + 40] for start in range(0, len(wanted), 40)]
        if not chunks:
            return
        with futures.ThreadPoolExecutor(max_workers=6) as pool:
            for batch in pool.map(self._read_chunk, chunks):
                self._blobs.update(batch)

    def files(self):
        """Chemins suivis sous ``crates/`` au commit contrôlé, triés."""
        if self._files is None:
            self._files = sorted(line for line in self.git("ls-tree", "-r", "--name-only", self.sha, "--", "crates").split("\n") if line)
        return self._files

    def crates(self):
        """Nom de paquet, de bibliothèque ou de binaire (soulignés) vers le dossier de sa crate."""
        if self._crates is None:
            self._crates = {}
            names = sorted({path.split("/")[1] for path in self.files() if path.count("/") >= 2})
            self.show_many("crates/%s/Cargo.toml" % name for name in names)
            for name in names:
                for package in re.findall(r'^name\s*=\s*"([^"]+)"', self.show("crates/%s/Cargo.toml" % name) or "", re.MULTILINE):
                    self._crates.setdefault(package.replace("-", "_"), "crates/" + name)
        return self._crates

    def crate_dir(self, target):
        """Dossier de la crate d'une cible de test, si journal et arbre le désignent sans ambiguïté."""
        if target["kind"] == "integration":
            suffix = "/tests/" + target["target"].rsplit("/", 1)[-1]
            matches = [path for path in self.files() if path.endswith(suffix)]
            return matches[0].rsplit("/tests/", 1)[0] if len(matches) == 1 else None
        return self.crates().get((target["target"] if target["kind"] == "doc" else target["binary"]).replace("-", "_"))

    def grep(self, pattern):
        """``(chemin, numéro, texte)`` des lignes de ``crates/`` qui vérifient l'expression, en un seul appel."""
        out = self.git("grep", "-n", "-I", "-E", pattern, self.sha, "--", "crates", check=False)
        rows = []
        for line in out.split("\n"):
            parts = line.split(":", 3)
            if len(parts) == 4 and parts[2].isdigit():
                rows.append((parts[1], int(parts[2]), parts[3]))
        return rows

    def fn_index(self):
        """``{fonction: [(chemin, ligne)]}`` de toutes les définitions de fonction de ``crates/``."""
        if self._fn_index is None:
            self._fn_index = defaultdict(list)
            pattern = (r"^[[:space:]]*(pub([[:space:]]*\([^)]*\))?[[:space:]]+)?(async[[:space:]]+)?"
                       r"(unsafe[[:space:]]+)?(const[[:space:]]+)?fn[[:space:]]+[A-Za-z_][A-Za-z0-9_]*")
            for path, number, content in self.grep(pattern):
                match = re.search(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)", content)
                if match:
                    self._fn_index[match.group(1)].append((path, number))
        return self._fn_index

    def marker_index(self):
        """``{chemin: [(ligne, marqueurs)]}`` des lignes de ``crates/`` qui citent une ligne de test ``T-…``."""
        if self._marker_index is None:
            self._marker_index = defaultdict(list)
            for path, number, content in self.grep(r"T[-_]F[0-9]{3}[-_][0-9]{3}"):
                self._marker_index[path].append((number, sorted({"F%s-%s" % found for found in T_MARKER.findall(content)})))
        return self._marker_index

    def marker_files(self):
        """Fichiers sources qui citent au moins une ligne de test ``T-…``."""
        return sorted(path for path in self.marker_index() if path.endswith(".rs"))

    def locate(self, fn_names):
        """``{fonction: [(chemin, ligne)]}`` des définitions des fonctions demandées."""
        index = self.fn_index()
        return {name: list(index.get(name, [])) for name in set(fn_names)}


def doc_block_markers(lines, index):
    """Marqueurs ``T-…`` des commentaires du bloc d'attributs qui précède la ligne ``index`` (0-based).

    Le bloc remonte tant qu'il rencontre attributs, lignes vides et commentaires ; un attribut
    écrit sur plusieurs lignes (``#[expect(\\n … \\n)]``) est suivi jusqu'à sa ligne d'ouverture.
    """
    markers, cursor, in_attribute, balance = set(), index - 1, False, 0
    while cursor >= 0:
        stripped = lines[cursor].strip()
        if stripped.startswith("//"):
            markers.update("F%s-%s" % found for found in T_MARKER.findall(stripped))
        elif in_attribute:
            balance += stripped.count("]") - stripped.count("[")
            if balance <= 0 and stripped.startswith("#"):
                in_attribute = False
        elif stripped.startswith(("#[", "#![")):
            in_attribute, balance = stripped.count("[") > stripped.count("]"), stripped.count("[") - stripped.count("]")
        elif stripped.count("]") > stripped.count("["):
            in_attribute, balance = True, stripped.count("]") - stripped.count("[")
        elif stripped != "":
            break
        cursor -= 1
    return sorted(markers)


def head_markers(lines):
    """Marqueurs ``T-…`` des lignes ``//!`` d'en-tête du fichier."""
    markers, cursor = set(), 0
    while cursor < len(lines) and (lines[cursor].strip() == "" or lines[cursor].lstrip().startswith("//!")):
        markers.update("F%s-%s" % found for found in T_MARKER.findall(lines[cursor]))
        cursor += 1
    return sorted(markers)


# --------------------------------------------------------------------------- entrées


def read_dossier(repo, features):
    """Lignes de test des features demandées : traçabilité et dossiers au commit contrôlé."""
    rows = json.loads(repo.show(".claude/testing/traceability.json") or "{}").get("requirements")
    if not isinstance(rows, list):
        raise InputError("traçabilité illisible au commit %s" % repo.sha)
    dossier = OrderedDict()
    for row in rows:
        if row.get("feature_id") not in features:
            continue
        test = row["test_id"]
        if test in dossier:
            raise InputError("%s déclarée deux fois dans la traçabilité" % test)
        if row["evidence_id"] != "EV-" + test[2:]:
            raise InputError("%s : la traçabilité attend la preuve %s" % (test, row["evidence_id"]))
        dossier[test] = OrderedDict([("feature", row["feature_id"]), ("requirement", row["requirement_id"]),
                                     ("acceptance", row["acceptance_id"]), ("evidence", row["evidence_id"]),
                                     ("feature_path", row["feature_path"]), ("demand", None)])
    for test, line in dossier.items():
        path = ".claude/%s/tests.md" % line["feature_path"]
        for row in (repo.show(path) or "").split("\n"):
            cells = [cell.strip() for cell in row.split("|")[1:-1]]
            if cells and re.search(r"(?<![A-Z0-9-])%s(?![0-9])" % re.escape(test), cells[0]):
                line["demand"] = " | ".join(cell for cell in cells if cell)
                break
        if line["demand"] is None:
            raise InputError("%s absente de %s au commit %s" % (test, path, repo.sha))
    if not dossier:
        raise InputError("aucune ligne de test pour %s dans la traçabilité" % ", ".join(sorted(features)))
    return dossier


def read_json_file(path, what):
    if path is None or not Path(path).exists():
        return None
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise InputError("%s illisibles (%s) : %s" % (what, error, path))


def read_notes(path):
    """Notes de couverture rédigées ligne par ligne : ce que la ligne demande en plus des témoins."""
    data = read_json_file(path, "notes de couverture")
    if data is None:
        return None
    if not isinstance(data.get("lines"), dict) or not re.fullmatch(r"[0-9a-f]{40}", str(data.get("written_against", ""))):
        raise InputError("notes de couverture mal formées (clés « written_against », « lines » attendues) : %s" % path)
    return data


def read_attachments(path):
    """Rattachements rédigés à la main pour des tests hors convention (rapport latéral seulement)."""
    data = read_json_file(path, "rattachements rédigés")
    if data is None:
        return {}
    if not isinstance(data.get("tests"), dict):
        raise InputError("rattachements mal formés (clé « tests » attendue) : %s" % path)
    return data["tests"]


def read_ci_summary(path):
    """Résumé d'une exécution de CI (JSON ``gh run view`` ou format texte du pilote)."""
    try:
        text = Path(path).read_text(encoding="utf-8")
    except OSError as error:
        raise InputError("résumé de CI illisible : %s" % error)
    if text.lstrip().startswith("{"):
        try:
            data = json.loads(text)
        except ValueError as error:
            raise InputError("résumé de CI JSON illisible (%s) : %s" % (error, path))
        jobs = OrderedDict()
        for item in data.get("jobs") or []:
            job_id = str(item.get("databaseId") or "")
            if not job_id.isdigit():
                continue
            failed_steps = [
                step.get("name", "?")
                for step in item.get("steps") or []
                if step.get("conclusion") == "failure"
            ]
            jobs[job_id] = {
                "name": item.get("name", "?"),
                "status": item.get("status", "?"),
                "conclusion": item.get("conclusion", "?"),
                "failed_steps": failed_steps,
            }
        summary = {
            "run": str(data.get("databaseId") or ""),
            "sha": data.get("headSha"),
            "conclusion": data.get("conclusion"),
            "status": data.get("status") or data.get("conclusion"),
            "finished": data.get("updatedAt") or "",
            "jobs": jobs,
        }
        if not (summary["run"] and summary["sha"] and summary["jobs"]):
            raise InputError("résumé de CI JSON incomplet (databaseId, headSha, jobs attendus) : %s" % path)
        return summary
    summary = {"run": None, "sha": None, "conclusion": None, "status": None, "finished": None, "jobs": OrderedDict()}
    for line in text.split("\n"):
        match = re.match(r"^exécution (\d+) : statut (\w+).*\((\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ)\)\s*$", line)
        if match:
            summary["run"], summary["status"], summary["finished"] = match.group(1), match.group(2), match.group(3)
            continue
        if line.startswith("nom="):
            match = re.search(r"\bSHA=([0-9a-f]{40})\b", line)
            summary["sha"] = match.group(1) if match else None
        elif line.startswith("statut="):
            match = re.search(r"\bconclusion=(\w+)", line)
            summary["conclusion"] = match.group(1) if match else None
        elif line.startswith("job "):
            cells = [cell.strip() for cell in re.split(r"\s*\|\s*", line[4:].strip())]
            if len(cells) >= 4 and cells[0].isdigit():
                summary["jobs"][cells[0]] = {"name": cells[1], "status": cells[2], "conclusion": cells[3], "failed_steps": []}
        elif line.strip().startswith("étape en échec :") and summary["jobs"]:
            summary["jobs"][next(reversed(summary["jobs"]))]["failed_steps"].append(line.strip()[len("étape en échec :"):].strip())
    if not (summary["run"] and summary["sha"] and summary["jobs"]):
        raise InputError("résumé de CI illisible (lignes « exécution », « nom=… SHA=… » et « job <id> | <nom> | "
                         "<statut> | <conclusion> » attendues) : %s" % path)
    return summary


def bench_commands(repo):
    """Commandes de test attendues, lues dans ``tools/bench/gates.sh`` au commit contrôlé."""
    gates = repo.show("tools/bench/gates.sh") or ""

    def var(name):
        match = re.search(r"^%s=(.*)$" % re.escape(name), gates, re.MULTILINE)
        return match.group(1).strip().strip('"') if match else ""

    def step(name):
        match = re.search(r"^\s*step %s \d+ (.*)$" % re.escape(name), gates, re.MULTILINE)
        return match.group(1).strip() if match else ""

    def expand(text):
        for name in ("cd_args", "toolchain"):
            text = text.replace("$" + name, var(name))
        return re.sub(r"\s+", " ", text).strip()

    out = {}
    if step("test"):
        out["test"] = expand(step("test"))
    if step("fixture-test"):
        names = ", ".join(re.findall(r"([A-Z0-9_]+)=", var("fixture_env")))
        skips = len(re.findall(r"--skip", var("fixture_skips")))
        command = expand(step("fixture-test").replace(var("fixture_env"), "").replace("$fixture_skips", ""))
        out["fixture"] = "%s, plus %d options --skip de gates.sh (tests payants « live_ » et entrées de fixture " \
                         "fille), avec %s posés sur les binaires construits et UNLEASH_LIVE_TESTS retiré" % (command, skips, names)
    return out


# --------------------------------------------------------------------------- rattacheur


def identity_of(target):
    """Identité d'une cible de test d'un journal à l'autre (les condensats de binaire changent)."""
    if target.get("crate"):
        return target["crate"] + "::" + target["target"]
    return "?::%s::%s" % (target["kind"], target["binary"])


def collect(logs, repo):
    """Indexe chaque test des journaux et applique la convention de nommage."""
    records, anomalies = OrderedDict(), []
    for log in logs:
        for target in log["targets"]:
            target["crate"] = repo.crate_dir(target)
            file = target_file(target["target"])
            for test in target["tests"]:
                name = test["name"]
                fn = last_segment(name)
                if target["kind"] == "doc":
                    match = DOCTEST_NAME.match(name)
                    fn = last_segment(match.group(1)) if match else fn
                test["fn"] = fn
                by_name, by_file = test_id_from(fn), test_id_from(file[:-3]) if file else None
                line, by = by_name, "nom du test"
                if by_name is None and by_file:
                    line, by = by_file, "fichier %s" % file
                if by_name and by_file and by_name != by_file:
                    anomalies.append("« %s » : le nom désigne T-%s-%s, le fichier %s T-%s-%s ; le nom du test l'emporte." % (
                        name, by_name[0], by_name[1], file, by_file[0], by_file[1]))
                key = (identity_of(target), name)
                record = records.setdefault(key, OrderedDict([
                    ("key", key), ("name", name), ("fn", fn), ("line", line), ("by", by), ("crate", target.get("crate")),
                    ("file", file), ("target", "%s (%s)" % (target["target"], target["binary"])), ("kind", target["kind"]),
                    ("source", None), ("source_line", None), ("statuses", OrderedDict())]))
                record["statuses"]["%s/%s" % (log["label"], target["pass"])] = (test, target)
    located = repo.locate(record["fn"] for record in records.values())
    for record in records.values():
        places = [place for place in located.get(record["fn"], [])
                  if record["crate"] is None or place[0].startswith(record["crate"] + "/")]
        if len(places) == 1:
            record["source"], record["source_line"] = places[0]
    repo.show_many(repo.marker_files())
    return records, anomalies


def record_markers(record, repo):
    """Marqueurs ``T-…`` du bloc d'attributs du test, puis de l'en-tête de son fichier source."""
    if record["source"] is None or not repo.marker_index().get(record["source"]):
        return [], []
    lines = (repo.show(record["source"]) or "").split("\n")
    return doc_block_markers(lines, record["source_line"] - 1), head_markers(lines)


def feature_of(record, features, repo):
    """Feature d'un test hors convention et signal qui la désigne, sinon ``(None, None)``."""
    feature = feature_from(record["fn"])
    if feature:
        return feature, "préfixe du nom du test"
    if record["file"] and feature_from(record["file"][:-3]):
        return feature_from(record["file"][:-3]), "préfixe du fichier de test %s" % record["file"]
    if record["crate"]:
        name = record["crate"].rsplit("/", 1)[-1]
        if FEATURE_CRATES.get(name):
            return FEATURE_CRATES[name], "crate %s, consacrée à la feature" % name
        path = record["crate"] + "/" + record["target"].split(" (")[0]
        if FEATURE_FILES.get(path):
            return FEATURE_FILES[path], "fichier de test %s, propre à la feature" % path
    block, _ = record_markers(record, repo)
    found = sorted({marker.split("-")[0] for marker in block} & set(features))
    if len(found) == 1:
        return found[0], "marqueur T-… au-dessus du test"
    return None, None


def propose(records, features, repo, attachments):
    """Rattachements proposés : tests d'une feature demandée que la convention ne rattache pas (ou rattache ailleurs)."""
    proposals = OrderedDict()
    for record in records.values():
        line = record["line"]
        if line and line[0] in features:
            prefix = "%s-%s" % line
            others = sorted({"F%s-%s" % found for found in CONVENTION_ANY.findall(record["fn"])} - {prefix})
            if others:
                proposals[record["key"]] = OrderedDict(record, feature=line[0], proposed=others[0], signal="nom du test",
                                                        basis="le nom du témoin compte aussi pour %s" % ", ".join(others),
                                                        counted="compté sous T-%s, cité aussi pour T-%s" % (prefix, others[0]))
            continue
        if line:
            continue
        hand = attachments.get(record["name"]) if isinstance(attachments.get(record["name"]), dict) else None
        feature, signal = (hand.get("feature"), "rattachement rédigé à la main") if hand and hand.get("feature") \
            else feature_of(record, features, repo)
        if feature is None or feature not in features:
            continue
        block, head = record_markers(record, repo)
        wanted = [marker for marker in block if marker.startswith(feature + "-")] or \
                 [marker for marker in head if marker.startswith(feature + "-")]
        if hand:
            proposed = hand.get("line")
            basis = "rattachement rédigé à la main : %s" % hand.get("basis", "sans motif")
        elif wanted and len(set(wanted)) == 1:
            proposed, basis = wanted[0], "marqueur %s dans %s" % (wanted[0], record["source"])
        else:
            proposed = None
            basis = "marqueurs du fichier, plusieurs lignes : %s" % ", ".join(sorted(set(wanted))) if wanted \
                else "aucun marqueur T-… au-dessus du test ni dans l'en-tête de %s" % record["source"] if record["source"] \
                else "fichier source non localisé"
        proposals[record["key"]] = OrderedDict(record, feature=feature, proposed=proposed, signal=signal,
                                                basis=basis, counted="non compté")
    return proposals


# --------------------------------------------------------------------------- faits


def line_key(test):
    """``('F003', '001')`` pour ``T-F003-001``."""
    return ("F" + test[3:6], test[7:10])


def status_of(records, note_entry=None, notes_match_sha=False):
    """Statut de la ligne et listes ``(origine, témoin, test)`` qui le déterminent."""
    ok, failed, ignored = [], [], []
    for record in records.values():
        for origin, (test, _) in record["statuses"].items():
            (ok if test["status"] == "ok" else failed if test["status"] == "FAILED" else ignored).append((origin, record, test))
    if failed:
        return "failed", ok, failed, ignored
    if not ok:
        return "not_run", ok, failed, ignored
    gaps = list(note_entry.get("gaps") or []) if note_entry else []
    full_verified = bool(
        notes_match_sha
        and note_entry is not None
        and note_entry.get("full_clauses_verified") is True
        and not gaps
        and not (note_entry.get("external_gates") or [])
        and not ignored
    )
    return ("passed" if full_verified else "partial"), ok, failed, ignored


def classify_bench(record, bench_label):
    """Statut d'un témoin sur le commit contrôlé, lu dans les journaux du banc."""
    seen = [(origin, test) for origin, (test, _) in record["statuses"].items() if origin.startswith(bench_label + "/")]
    statuses = [test["status"] for _, test in seen]
    if record["statuses"].get(bench_label + "/campaign", (None, None))[0] is not None \
            and record["statuses"][bench_label + "/campaign"][0]["status"] == "ok":
        return "campaign_ok"
    if "ok" in statuses:
        return "fixture_ok"
    if "FAILED" in statuses:
        return "failed"
    if "ignored" in statuses:
        return "ignored"
    return "absent"


def classify_ci(record):
    """Statut d'un témoin lu dans les journaux de CI seuls."""
    statuses = [test["status"] for _, (test, _) in record["statuses"].items()]
    if "FAILED" in statuses:
        return "failed"
    if any(origin.endswith("/campaign") and test["status"] == "ok" for origin, (test, _) in record["statuses"].items()):
        return "campaign_ok"
    if any(origin.endswith("/fixture") and test["status"] == "ok" for origin, (test, _) in record["statuses"].items()):
        return "fixture_ok"
    if "ignored" in statuses:
        return "ignored"
    return "absent"


def coverage(records, job_label):
    """Nombre de témoins de la ligne par statut sur un job de CI."""
    counts = OrderedDict([("ok", 0), ("FAILED", 0), ("ignored", 0), ("absent", 0)])
    for record in records.values():
        statuses = [test["status"] for origin, (test, _) in record["statuses"].items() if origin.startswith(job_label + "/")]
        for status in ("FAILED", "ok", "ignored"):
            if status in statuses:
                counts[status] += 1
                break
        else:
            counts["absent"] += 1
    return counts


def ci_job_state(log, job):
    """Campagne et étape fixture d'un job de CI, lues dans son journal et le résumé."""
    campaign = [item for item in log["targets"] if item["pass"] == "campaign"]
    fixture = [item for item in log["targets"] if item["pass"] == "fixture"]
    interrupted = any(group and group.startswith("cargo test") for _, group, _ in log["errors"])
    return {"conclusion": job["conclusion"], "failed_steps": list(job["failed_steps"]), "interrupted": interrupted,
            "campaign_suites": len(campaign), "campaign_totals": suite_totals(campaign),
            "fixture_suites": len(fixture), "fixture_totals": suite_totals(fixture),
            "fixture_ran": bool(fixture)}


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def rel_display(path, roots):
    """Chemin relatif à la première racine qui le contient (dépôt, puis checkout principal), sinon chemin reçu."""
    resolved = Path(path).resolve()
    for root in roots:
        try:
            return str(resolved.relative_to(Path(root).resolve()))
        except ValueError:
            continue
    return str(path)


def origin_text(origin, bench_label):
    label, pass_kind = origin.split("/", 1)
    where = "campagne" if pass_kind == "campaign" else "étape fixture"
    return ("banc, %s" % where) if label == bench_label else "%s, %s" % (label, where)


# --------------------------------------------------------------------------- textes


def campaign_totals_text(totals):
    text = "%d sorties de suite, %d réussites, %d échec(s), %d ignoré(s)" % (
        totals["suites"], totals["passed"], totals["failed"], totals["ignored"])
    if totals["filtered"]:
        text += ", %d filtré(s)" % totals["filtered"]
    if totals["failed_suites"]:
        text += ", %d suite(s) en échec" % totals["failed_suites"]
    return text


def ignored_text(ignored, bench_label):
    return "; ".join(sorted({"« %s » (%s ; %s)" % (record["name"], test["reason"] or "sans motif", origin_text(origin, bench_label))
                             for origin, record, test in ignored}))


def render_command(logs, ci_summary, commands, roots):
    parts = []
    for log in logs:
        if log["kind"] != "bench":
            continue
        if log["pass"] == "campaign":
            text = "banc Docker partagé, contrôle combiné (%s)" % ", ".join(log["sections"]) if log["sections"] \
                else "banc Docker partagé, journal de campagne"
            if commands.get("test"):
                text += " ; commande de test attendue d'après tools/bench/gates.sh au commit contrôlé (non retranscrite dans le journal) : %s" % commands["test"]
            else:
                text += " ; commande non retranscrite dans le journal"
            parts.append(text + " ; journal : %s" % rel_display(log["path"], roots))
        elif log["pass"] == "fixture":
            text = "étape « tests à binaires de fixture » (tools/bench/gates.sh, portée fixture : tests #[ignore] exécutés avec les " \
                   "binaires unleash, unleash-process-host et unleash-agent-worker construits de la même source)"
            if commands.get("fixture"):
                text += " ; commande attendue d'après gates.sh (non retranscrite dans le journal) : %s" % commands["fixture"]
            parts.append(text + " ; journal : %s" % rel_display(log["path"], roots))
    if ci_summary:
        jobs = ", ".join("%s (%s)" % (job["name"], job_id) for job_id, job in ci_summary["jobs"].items() if job["name"].startswith("Rust"))
        parts.append("CI GitHub Actions, exécution %s sur %s : journaux des jobs %s" % (ci_summary["run"], ci_summary["sha"], jobs))
    return " ; ".join(parts)


def render_environment(logs):
    environment = OrderedDict()
    if any(log["kind"] == "bench" for log in logs):
        environment["os"] = "conteneur Docker du banc partagé (système non relevé dans le journal)"
        environment["rustc"] = "non relevé dans le journal"
    for log in logs:
        if log["kind"] == "ci":
            env = log["environment"]
            environment["ci " + log["label"]] = "GitHub Actions, image %s %s, toolchain %s (journal du job %s)" % (
                env.get("image", "non relevée dans le journal"), env.get("image_version", "de version non relevée"),
                env.get("toolchain", "non relevé dans le journal"), log.get("job_id", "?"))
    return environment


def render_limits(context, line, result, ok, failed, ignored):
    """Limites honnêtes de la preuve : ce qui a tourné, où, et ce que la ligne demande en plus."""
    records = context["by_line"].get(line, {})
    has_bench = bool(context["bench_totals"])
    if has_bench:
        intro = ("Preuve lue dans des journaux d'exécution par tools/qualification/gen_m2_evidence.py ; aucun test n'a été "
                 "relancé pour l'écrire. Campagne du banc Docker sur le commit %s (%s) ; étape « tests à binaires de fixture » "
                 "du même banc (%s)." % (context["sha"], context["bench_totals"]["campaign"], context["bench_totals"]["fixture"]))
    else:
        intro = ("Preuve lue dans des journaux d'exécution CI par tools/qualification/gen_m2_evidence.py ; aucun test n'a été "
                 "relancé pour l'écrire. Exécution CI %s sur le commit %s (%s)." % (
                     context["ci_summary"]["run"], context["sha"], context["ci_totals_text"]))
    out = [intro]
    if not records:
        out.append("Résultat not_run : aucun test rattaché à cette ligne par la convention de nommage ne figure dans les "
                   "journaux. Information, pas un échec.")
    elif result == "not_run":
        out.append("Résultat not_run : aucun des %d témoin(s) rattaché(s) n'a été exécuté. Information, pas un échec." % len(records))
    else:
        counts = OrderedDict((kind, 0) for kind in ("campaign_ok", "fixture_ok", "failed", "ignored", "absent"))
        for record in records.values():
            kind = classify_bench(record, context["bench_label"]) if has_bench else classify_ci(record)
            counts[kind] += 1
        bases = ", ".join(sorted({record["by"] for record in records.values()}))
        parts = []
        if has_bench:
            if counts["campaign_ok"]:
                parts.append("%d « ok » dans la campagne du banc" % counts["campaign_ok"])
            if counts["fixture_ok"]:
                parts.append("%d ignoré(s) de la campagne et « ok » à l'étape « tests à binaires de fixture »" % counts["fixture_ok"])
            if counts["failed"]:
                parts.append("%d en échec dans le banc" % counts["failed"])
            if counts["ignored"]:
                parts.append("%d resté(s) ignoré(s)" % counts["ignored"])
            if counts["absent"]:
                parts.append("%d absent(s) des journaux du banc" % counts["absent"])
        else:
            if counts["campaign_ok"]:
                parts.append("%d « ok » en campagne CI" % counts["campaign_ok"])
            if counts["fixture_ok"]:
                parts.append("%d ignoré(s) de la campagne et « ok » à l'étape « tests à binaires de fixture » CI" % counts["fixture_ok"])
            if counts["failed"]:
                parts.append("%d en échec en CI" % counts["failed"])
            if counts["ignored"]:
                parts.append("%d resté(s) ignoré(s)" % counts["ignored"])
            if counts["absent"]:
                parts.append("%d absent(s) des journaux CI fournis" % counts["absent"])
        out.append("Témoins rattachés par la convention de nommage (%s) : %d, dont %s." % (bases, len(records), ", ".join(parts)))
    if ignored and result != "not_run":
        out.append("Témoins restés ignorés, non exécutés : %s." % ignored_text(ignored, context["bench_label"]))
    elif ignored:
        out.append("Témoins ignorés : %s." % ignored_text(ignored, context["bench_label"]))
    if failed:
        items = []
        for origin, record, test in failed:
            elsewhere = sorted({origin_text(other, context["bench_label"]) for other, _, other_test in ok
                                if other_test["name"] == test["name"] and other != origin})
            detail = failure_detail(record["statuses"][origin][1], test["name"])
            items.append("« %s » (%s : %s%s)" % (record["name"], origin_text(origin, context["bench_label"]), detail,
                                                 " ; « ok » en %s" % ", ".join(elsewhere) if elsewhere else ""))
        out.append("Échec(s) observé(s) : %s." % " ; ".join(items))
    out.append(environment_sentence(context, records))
    out.append("La ligne %s du dossier (tests.md) demande : « %s »." % (line, context["dossier"][line]["demand"]))
    out.append(notes_sentence(context, line))
    proposals = [item for item in context["proposals"].values() if item["counted"] == "non compté" and item.get("proposed_line") == line]
    if proposals:
        out.append("Rattachements proposés hors convention, non comptés : %d (voir le rapport latéral)." % len(proposals))
    secondary = [item for item in context["proposals"].values() if item["counted"] != "non compté" and item["proposed"] == line]
    if secondary:
        out.append("Un ou plusieurs témoins comptés sous une autre ligne citent aussi celle-ci dans leur nom : "
                   "non comptés ici, voir le rapport latéral.")
    return " ".join(out)


def notes_sentence(context, line):
    notes = context["notes"]
    if notes is None or line not in notes["lines"]:
        return "Comparaison entre cette ligne et ses témoins non rédigée : à faire avant de compter la ligne comme couverte."
    entry = notes["lines"][line]
    scope, gaps = list(entry.get("scope") or []), list(entry.get("gaps") or [])
    if notes["written_against"] != context["sha"]:
        gaps.append("notes de couverture rédigées contre %s, à relire sur ce commit" % notes["written_against"][:8])
    if not scope and not gaps:
        return "Comparaison entre cette ligne et ses témoins non rédigée : à faire avant de compter la ligne comme couverte."
    text = []
    if scope:
        text.append("Portée des témoins, d'après leurs noms, leurs sources et le dossier : %s" % " ".join(scope))
    text.append("Non établi par ces témoins : %s." % (" ; ".join(gaps) if gaps else "aucun écart rédigé"))
    return " ".join(text)


def environment_sentence(context, records):
    """Couverture macOS et Linux hébergées de la ligne, et état général de la CI donnée."""
    if not context["ci_summary"]:
        return "Banc Docker uniquement (conteneur Linux sans réseau) : macOS non couvert pour cette ligne."
    parts = []
    for job_id, job in context["ci_summary"]["jobs"].items():
        if not job["name"].startswith("Rust"):
            continue
        log = context["ci_logs"].get(job["name"])
        if log is None:
            parts.append("%s : %s, journal non fourni" % (job["name"], job["conclusion"]))
            continue
        state = ci_job_state(log, job)
        counts = coverage(records, job["name"])
        detail = []
        if counts["ok"]:
            detail.append("%d « ok »" % counts["ok"])
        if counts["FAILED"]:
            detail.append("%d en échec" % counts["FAILED"])
        if counts["ignored"]:
            detail.append("%d ignoré(s) sur ce runner" % counts["ignored"])
        if counts["absent"]:
            detail.append("%d non atteint(s) : campagne de ce runner arrêtée après %d sorties de suite sur %d" % (
                counts["absent"], state["campaign_suites"], context["bench_suites"]) if state["interrupted"]
                else "%d non exécuté(s) sur ce runner" % counts["absent"])
        verdict = " à l'étape « %s »" % job["failed_steps"][0] if job["failed_steps"] else ""
        if not state["fixture_ran"]:
            verdict += ", étape « tests à binaires de fixture » non exécutée sur ce runner"
        else:
            verdict += ", étape « tests à binaires de fixture » exécutée (%d tests, %d échec(s))" % (
                state["fixture_totals"]["passed"] + state["fixture_totals"]["failed"], state["fixture_totals"]["failed"])
        parts.append("%s : %s%s ; témoin(s) de la ligne : %s" % (
            job["name"], job["conclusion"], verdict, ", ".join(detail) if detail else "aucun"))
    drift = "arbre Rust identique à celui du commit contrôlé"
    if context["drift"]:
        drift = "arbre Rust différent de celui du commit contrôlé par %d fichier(s), liste dans le rapport latéral" % len(context["drift"])
    prefix = ("Environnements : banc Docker (conteneur Linux sans réseau) et CI hébergée"
              if context["bench_totals"] else "Environnements : CI hébergée uniquement")
    return ("%s, exécution %s sur %s (%s) ; %s. "
            "La CI n'exécute que les tests non ignorés et les tests à binaires de fixture : les autres tests ignorés "
            "n'y tournent sur aucun runner." % (prefix, context["ci_summary"]["run"], context["ci_summary"]["sha"], drift, " ; ".join(parts)))


# --------------------------------------------------------------------------- rapport latéral


def cell(value):
    return str(value).replace("|", "\\|").replace("\n", " ")


def status_word(status):
    return {"ok": "ok", "FAILED": "ÉCHEC", "ignored": "ignoré"}.get(status, "—")


def status_marks(record, logs):
    """Statut d'un témoin dans chaque passe de chaque journal, dans l'ordre des journaux."""
    marks = []
    for log in logs:
        for pass_kind in (["campaign", "fixture"] if log["kind"] == "ci" else [log["pass"]]):
            seen = record["statuses"].get("%s/%s" % (log["label"], pass_kind))
            marks.append("%s/%s : %s" % (log["label"], "campagne" if pass_kind == "campaign" else "fixture",
                                         status_word(seen[0]["status"]) if seen else "—"))
    return " ; ".join(marks)


def rust_jobs(context):
    """Jobs Rust du résumé de CI, dans l'ordre du résumé."""
    if not context["ci_summary"]:
        return []
    return [job for job in context["ci_summary"]["jobs"].values() if job["name"].startswith("Rust")]


def render_side_report(context):
    """Rapport latéral : entrées, chiffres, lignes, rattachements proposés, anomalies."""
    c = context
    jobs = rust_jobs(c)
    title = "# Rapport latéral des preuves du jalon M2" if set(c["features"]) == {"F003", "F011", "F012"} \
        else "# Rapport latéral des preuves (%s)" % ", ".join(c["features"])
    out = [title, "",
           "Généré par `tools/qualification/gen_m2_evidence.py` avec l'horodatage %s. Une nouvelle exécution l'écrase : "
           "ne pas l'éditer." % c["observed_at"], "",
           "Commit contrôlé : `%s`. Features : %s. Aucun test n'a été lancé pour ce rapport." % (
               c["sha"], ", ".join(sorted(c["features"]))), "",
           "## Entrées", "",
           "| Rôle | Fichier | SHA-256 | En-tête de commit | Marqueur terminal | CODES |",
           "| --- | --- | --- | --- | --- | --- |"]
    for log in c["logs"]:
        role = "banc, %s" % ("campagne" if log["pass"] == "campaign" else "étape fixture") if log["kind"] == "bench" \
            else "CI, %s" % log["label"]
        out.append("| %s | `%s` | `%s` | %s | %s | %s |" % (
            role, rel_display(log["path"], c["roots"]), sha256_file(log["path"]), log["sha"] or "—",
            "%s %s" % log["terminal"] if log["terminal"] else "—", log["codes"] or "—"))
    if c["ci_summary"]:
        out += ["", "Résumé de CI `%s` : exécution %s sur `%s`, conclusion `%s`, terminée à %s." % (
            rel_display(c["ci_summary_path"], c["roots"]), c["ci_summary"]["run"], c["ci_summary"]["sha"],
            c["ci_summary"]["conclusion"], c["ci_summary"]["finished"]), "",
            "| Job | Identifiant | Conclusion | Étape(s) en échec | Journal fourni |", "| --- | --- | --- | --- | --- |"]
        for job_id, job in c["ci_summary"]["jobs"].items():
            out.append("| %s | %s | %s | %s | %s |" % (
                cell(job["name"]), job_id, job["conclusion"], cell("; ".join(job["failed_steps"])) or "—",
                "oui" if job["name"] in c["ci_logs"] else "non"))
        tree = "identique" if not c["drift"] else "%d fichier(s) différent(s) : %s" % (
            len(c["drift"]), ", ".join("`%s`" % path for path in c["drift"]))
        out += ["", "Arbre Rust de la CI contre le commit contrôlé (`git diff --name-only` sur %s) : %s." % (
            ", ".join("`%s`" % path for path in RUST_TREE_PATHS), tree)]
    out += ["", "## Chiffres lus dans les journaux", "",
            "| Journal | Passe | Cibles | Sorties de suite | Réussites | Échecs | Ignorés | Filtrés | Suites en échec |",
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    for log in c["logs"]:
        for pass_kind in (["campaign", "fixture"] if log["kind"] == "ci" else [log["pass"]]):
            targets = [item for item in log["targets"] if item["pass"] == pass_kind]
            totals = suite_totals(targets)
            if totals["suites"] == 0:
                continue
            out.append("| %s | %s | %d | %d | %d | %d | %d | %d | %d |" % (
                cell(log["label"]), pass_kind, len(targets), totals["suites"], totals["passed"], totals["failed"],
                totals["ignored"], totals["filtered"], totals["failed_suites"]))
    header = ["Feature", "Test", "Preuve", "Exigence", "Statut", "Témoins", "Rattachement"]
    if c["bench_totals"]:
        header.append("Banc : ok campagne / ok fixture / échec / ignoré / absent")
    header += ["%s : ok / échec / ignoré / non exécuté" % cell(job["name"]) for job in jobs]
    out += ["", "## Lignes de test", "", "| %s |" % " | ".join(header), "|%s" % (" --- |" * len(header))]
    for line, info in c["dossier"].items():
        records = c["by_line"].get(line, {})
        bases = ", ".join(sorted({record["by"].split()[0] for record in records.values()})) or "—"
        extra = []
        for job in jobs:
            if job["name"] not in c["ci_logs"]:
                extra.append("journal non fourni")
                continue
            marks = coverage(records, job["name"])
            extra.append("%d / %d / %d / %d" % (marks["ok"], marks["FAILED"], marks["ignored"], marks["absent"]))
        row = [info["feature"], line, info["evidence"], info["requirement"], c["results"][line][0], str(len(records)), bases]
        if c["bench_totals"]:
            counts = OrderedDict((kind, 0) for kind in ("campaign_ok", "fixture_ok", "failed", "ignored", "absent"))
            for record in records.values():
                counts[classify_bench(record, c["bench_label"])] += 1
            row.append("%d / %d / %d / %d / %d" % (counts["campaign_ok"], counts["fixture_ok"], counts["failed"], counts["ignored"], counts["absent"]))
        row += extra
        out.append("| %s |" % " | ".join(row))
    out += ["", "## Rattachements proposés (hors convention, non comptés)", ""]
    if not c["proposals"]:
        out += ["Aucun.", ""]
    else:
        out += ["Tests d'une feature du jalon que la convention de nommage ne rattache à aucune ligne, ou dont le nom "
                "cite une autre ligne que celle où ils comptent. Ils ne comptent dans aucune preuve. « Ligne proposée » "
                "est une lecture à confirmer : renommer le test selon la convention, ou accepter le rattachement, "
                "appartient à ROOT.", ""]
        header = ["Test", "Cible", "Source", "Feature (signal)", "Compté", "Ligne proposée", "Base", "Statuts par journal"]
        out += ["| %s |" % " | ".join(header), "|%s" % (" --- |" * len(header))]
        for record in sorted(c["proposals"].values(), key=lambda item: (item["feature"], item.get("proposed") or "~", item["name"])):
            out.append("| %s |" % " | ".join([
                "`%s`" % cell(record["name"]), cell(record["target"]), "`%s`" % cell(record["source"] or "source non localisée"),
                "%s (%s)" % (record["feature"], cell(record["signal"])), cell(record["counted"]),
                cell(record.get("proposed") or "à décider"), cell(record["basis"]), cell(status_marks(record, c["logs"]))]))
        out.append("")
    out += ["", "## Anomalies", ""]
    anomalies = list(c["anomalies"])
    for log in c["logs"]:
        if log["kind"] == "bench" and log["terminal"] is None:
            anomalies.append("%s : marqueur terminal du banc absent du journal." % rel_display(log["path"], c["roots"]))
        if log["kind"] == "bench" and log["terminal"] and log["terminal"][1] != 0:
            anomalies.append("%s : marqueur terminal de code %d." % (rel_display(log["path"], c["roots"]), log["terminal"][1]))
        if log["kind"] == "bench" and log["pass"] == "campaign" and log["codes"] and re.search(r"=(?!0\b)\d+", log["codes"]):
            anomalies.append("%s : CODES %s." % (rel_display(log["path"], c["roots"]), log["codes"]))
        anomalies += ["%s : %s." % (log["label"], warning) for warning in log["warnings"]]
    missing = [line for line in c["dossier"] if c["notes"] is None or line not in c["notes"]["lines"]]
    if c["notes"] is not None and c["notes"]["written_against"] != c["sha"]:
        anomalies.append("Notes de couverture rédigées contre %s, et non contre le commit contrôlé." % c["notes"]["written_against"])
    anomalies += ["Ligne %s : comparaison avec le dossier non rédigée." % line for line in missing]
    anomalies += sorted({"Témoin « %s » : définition non localisée sous %s." % (record["name"], record["crate"] or "crates/")
                         for record in c["records"].values() if record["line"] and record["line"][0] in c["features"] and record["source"] is None})
    out += ["- %s" % item for item in anomalies] or ["Aucune."]
    out += ["", "## Notes de couverture", ""]
    if c["notes"] is None:
        out.append("Aucun fichier de notes : les preuves portent « comparaison non rédigée ».")
    else:
        out.append("Notes rédigées contre `%s` le %s." % (c["notes"]["written_against"], c["notes"].get("written_on", "date non relevée")))
    out += ["", "## Témoins par ligne", ""]
    for line, info in c["dossier"].items():
        records = c["by_line"].get(line, {})
        out += ["### %s — %s (%d témoin(s))" % (line, c["results"][line][0], len(records)), ""]
        if not records:
            out.append("Aucun témoin rattaché par la convention de nommage.")
        for record in sorted(records.values(), key=lambda item: (item["name"], item["key"][0])):
            marks = []
            for log in c["logs"]:
                passes = ["campaign", "fixture"] if log["kind"] == "ci" else [log["pass"]]
                for pass_kind in passes:
                    seen = record["statuses"].get("%s/%s" % (log["label"], pass_kind))
                    if seen:
                        marks.append("%s/%s : %s%s" % (log["label"], pass_kind, seen[0]["status"], " (%s)" % seen[0]["reason"] if seen[0]["reason"] else ""))
            out.append("- `%s` — %s ; %s ; %s" % (record["name"], record["source"] or "source non localisée",
                                                 "rattaché par le %s" % record["by"], " ; ".join(marks)))
        out.append("")
    return "\n".join(out).rstrip("\n") + "\n"


# --------------------------------------------------------------------------- programme


def run(args):
    here = Path(__file__).resolve()
    repo_root = Path(args.repo) if args.repo else here.parents[2]
    repo = Repo(repo_root)
    repo.sha = repo.rev_parse(args.sha)
    common = repo.git("rev-parse", "--path-format=absolute", "--git-common-dir").strip()
    roots = [repo_root, Path(common).parent]
    features = sorted({name.strip() for name in args.features.split(",") if name.strip()})
    if not features or not all(re.fullmatch(r"F\d{3}", feature) for feature in features):
        raise InputError("--features : identifiants FNNN séparés par des virgules attendus")
    if args.observed_at is not None and not INSTANT.match(args.observed_at):
        raise InputError("--observed-at : instant UTC « AAAA-MM-JJTHH:MM:SSZ » attendu")
    observed_at = args.observed_at or datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    if args.observed_at is None:
        print("avertissement : --observed-at absent, horodatage à l'heure courante (%s) ; la sortie n'est pas reproductible" % observed_at,
              file=sys.stderr)
    if bool(args.campaign_log) != bool(args.fixture_log):
        raise InputError("--campaign-log et --fixture-log doivent être fournis ensemble")
    if not args.campaign_log and not (args.ci_summary and args.ci_job_log):
        raise InputError("fournir (--campaign-log et --fixture-log) et/ou (--ci-summary avec --ci-job-log)")
    logs = []
    if args.campaign_log and args.fixture_log:
        for role, path, pass_kind in (("campagne", args.campaign_log, "campaign"), ("étape fixture", args.fixture_log, "fixture")):
            try:
                text = Path(path).read_text(encoding="utf-8", errors="replace")
            except OSError as error:
                raise InputError("journal %s illisible : %s" % (role, error))
            log = parse_test_log(text, BENCH, str(path), "bench", pass_kind)
            if log["sha"] != repo.sha:
                raise InputError("journal %s : en-tête commit=%s, attendu %s" % (role, log["sha"], repo.sha))
            logs.append(log)
        bench_suites = len([item for item in logs[0]["targets"] if item["pass"] == "campaign"])
    else:
        bench_suites = 0
    ci_summary = read_ci_summary(args.ci_summary) if args.ci_summary else None
    ci_logs = OrderedDict()
    drift = []
    if ci_summary:
        ci_sha = repo.rev_parse(ci_summary["sha"])
        drift = sorted(line for line in repo.git("diff", "--name-only", repo.sha, ci_sha, "--", *RUST_TREE_PATHS).split("\n") if line)
        if drift and not args.allow_ci_tree_drift:
            raise InputError("l'arbre Rust de la CI (%s) diffère du commit contrôlé par %d fichier(s) : %s ; passer "
                             "--allow-ci-tree-drift pour l'accepter et le signaler" % (ci_sha, len(drift), ", ".join(drift)))
        for item in args.ci_job_log:
            job_id, _, path = item.partition("=")
            if job_id not in ci_summary["jobs"]:
                raise InputError("job de CI %s absent du résumé %s" % (job_id, args.ci_summary))
            job = ci_summary["jobs"][job_id]
            try:
                text = Path(path).read_text(encoding="utf-8", errors="replace")
            except OSError as error:
                raise InputError("journal du job %s illisible : %s" % (job_id, error))
            log = parse_test_log(text, job["name"], str(path), "ci")
            log["job_id"] = job_id
            ci_logs[job["name"]] = log
            logs.append(log)
    elif args.ci_job_log:
        raise InputError("--ci-job-log exige --ci-summary")
    if not bench_suites:
        bench_suites = max((len([item for item in log["targets"] if item["pass"] == "campaign"]) for log in ci_logs.values()), default=0)
    dossier = read_dossier(repo, features)
    commands = bench_commands(repo)
    is_m2 = set(features) == {"F003", "F011", "F012"}
    notes = read_notes(args.notes if args.notes is not None else (here.with_name("m2-line-notes.json") if is_m2 else None))
    attachments = read_attachments(args.attachments if args.attachments is not None else (here.with_name("m2-attachments.json") if is_m2 else None))
    records, anomalies = collect(logs, repo)
    proposals = propose(records, set(features), repo, attachments)
    for proposal in proposals.values():
        proposal["proposed_line"] = "T-%s" % proposal["proposed"] if proposal.get("proposed") else None
    by_line = OrderedDict((line, OrderedDict((key, record) for key, record in records.items()
                                             if record["line"] == line_key(line))) for line in dossier)
    notes_match_sha = notes is not None and notes.get("written_against") == repo.sha
    results = OrderedDict(
        (
            line,
            status_of(
                by_line[line],
                notes["lines"].get(line) if notes else None,
                notes_match_sha,
            ),
        )
        for line in dossier
    )
    totals = {}
    for log in logs:
        if log["kind"] == "bench":
            targets = log["targets"]
            total = suite_totals(targets)
            if log["pass"] == "campaign":
                totals["campaign"] = campaign_totals_text(total)
            else:
                totals["fixture"] = "%d tests exécutés, %d réussites, %d échec(s), %d ignoré(s)" % (
                    total["passed"] + total["failed"], total["passed"], total["failed"], total["ignored"])
    ci_totals_parts = []
    for log in ci_logs.values():
        camp = suite_totals([item for item in log["targets"] if item["pass"] == "campaign"])
        fix = suite_totals([item for item in log["targets"] if item["pass"] == "fixture"])
        ci_totals_parts.append("%s : campagne %s ; fixture %d exécuté(s), %d réussites, %d échec(s)" % (
            log["label"], campaign_totals_text(camp), fix["passed"] + fix["failed"], fix["passed"], fix["failed"]))
    context = {
        "sha": repo.sha, "features": features, "observed_at": observed_at, "logs": logs, "dossier": dossier,
        "records": records, "by_line": by_line, "results": results, "proposals": proposals, "anomalies": anomalies,
        "notes": notes, "bench_label": BENCH, "bench_totals": totals, "bench_suites": bench_suites,
        "ci_totals_text": " ; ".join(ci_totals_parts),
        "ci_summary": ci_summary, "ci_summary_path": args.ci_summary, "ci_logs": ci_logs, "drift": drift,
        "roots": roots,
    }
    command = render_command(logs, ci_summary, commands, roots)
    environment = render_environment(logs)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    counts = OrderedDict((status, 0) for status in ("passed", "partial", "failed", "not_run"))
    for line, info in dossier.items():
        result, ok, failed, ignored = results[line]
        counts[result] += 1
        evidence = OrderedDict([
            ("evidence_id", info["evidence"]), ("test_id", line), ("requirement_id", info["requirement"]),
            ("commit", repo.sha), ("command", command), ("environment", environment), ("result", result),
            ("observed_at", observed_at),
            ("artifacts", sorted({record["source"] for record in by_line[line].values() if record["source"]})),
            ("limits", render_limits(context, line, result, ok, failed, ignored))])
        if tuple(evidence) != EVIDENCE_KEYS:
            raise InputError("clés de preuve inattendues : %s" % tuple(evidence))
        (out / ("%s.json" % info["evidence"])).write_text(json.dumps(evidence, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.side_report:
        report = Path(args.side_report)
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(render_side_report(context), encoding="utf-8")
    print("preuves écrites dans %s : %d passées, %d partielles, %d en échec, %d not_run (%d lignes) ; commit %s" % (
        out, counts["passed"], counts["partial"], counts["failed"], counts["not_run"], len(dossier), repo.sha))
    for line, (result, _, _, _) in results.items():
        print("  %-11s %s" % (result, line))
    print("rattachements proposés, non comptés : %d" % len([p for p in proposals.values() if p["counted"] == "non compté"]))
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Preuves EV d'un jalon lues dans des journaux d'exécution réels.")
    parser.add_argument("--sha", required=True, help="commit contrôlé des journaux")
    parser.add_argument("--campaign-log", help="journal de la campagne de tests du banc")
    parser.add_argument("--fixture-log", help="journal de l'étape « tests à binaires de fixture »")
    parser.add_argument("--ci-summary", help="résumé d'exécution de CI écrit par le pilote de publication")
    parser.add_argument("--ci-job-log", action="append", default=[], metavar="ID=JOURNAL",
                        help="journal d'un job Rust de la CI, à répéter (exige --ci-summary)")
    parser.add_argument("--out", required=True, help="répertoire des preuves (qualification/evidence)")
    parser.add_argument("--side-report", help="rapport latéral à écrire (Markdown)")
    parser.add_argument("--repo", help="racine du dépôt Git (défaut : celle du script)")
    parser.add_argument("--observed-at", help="instant d'observation UTC « AAAA-MM-JJTHH:MM:SSZ »")
    parser.add_argument("--features", default="F003,F011,F012", help="features du jalon (défaut F003,F011,F012)")
    parser.add_argument("--notes", help="notes de couverture par ligne (défaut : m2-line-notes.json à côté du script)")
    parser.add_argument("--attachments", help="rattachements rédigés (défaut : m2-attachments.json à côté du script)")
    parser.add_argument("--allow-ci-tree-drift", action="store_true",
                        help="accepter un arbre Rust de CI différent de celui du commit contrôlé et le signaler")
    args = parser.parse_args(argv)
    try:
        return run(args)
    except InputError as error:
        parser.exit(2, "gen_m2_evidence: %s\n" % error)


if __name__ == "__main__":
    sys.exit(main())
