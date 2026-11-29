#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Report R7 test references and accepted evidence from committed trees."""

import argparse
from collections import Counter
from io import BytesIO
import json
from pathlib import Path
import re
import subprocess
import tarfile


TRACE = ".claude/testing/traceability.json"
EVIDENCE = "qualification/evidence"
TEST_PATTERN = r"t[-_]f[0-9]{3}[-_][0-9]{3}"
TEST_ID = re.compile(rf"(?<![a-z0-9]){TEST_PATTERN}(?![0-9])", re.IGNORECASE | re.ASCII)
EVIDENCE_PATH = re.compile(rf"{EVIDENCE}/(EV-F[0-9]{{3}}-[0-9]{{3}})\.json")


def git(repo, *args, allowed=(0,)):
    result = subprocess.run(["git", "-C", str(repo), *args], capture_output=True)
    if result.returncode not in allowed or (result.returncode and result.stderr):
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError(f"git {args[0]} ({result.returncode}) {detail}")
    return result.stdout


def read_catalog(repo, revision):
    archive_bytes = git(repo, "archive", "--format=tar", revision, "--", TRACE, EVIDENCE)
    with tarfile.open(fileobj=BytesIO(archive_bytes), mode="r:") as archive:
        catalog = archive.getmember(TRACE)
        if not catalog.isfile():
            raise ValueError(f"Catalogue R7 illisible dans {revision}")
        catalog_data = json.load(archive.extractfile(catalog))
        requirements = catalog_data.get("requirements") if isinstance(catalog_data, dict) else None
        if not isinstance(requirements, list):
            raise ValueError(f"Liste d’exigences R7 invalide dans {revision}")
        for row in requirements:
            if not isinstance(row, dict) or any(not isinstance(row.get(key), str) for key in (
                "requirement_id", "test_id", "evidence_id", "feature_id"
            )):
                raise ValueError(f"Exigence R7 mal formée dans {revision}")
        for key in ("requirement_id", "test_id", "evidence_id"):
            if len({row[key] for row in requirements}) != len(requirements):
                raise ValueError(f"Identifiants {key} en double dans {revision}")
        by_evidence = {row["evidence_id"]: row for row in requirements}
        passed = set()
        for member in archive:
            match = EVIDENCE_PATH.fullmatch(member.name)
            if not match:
                continue
            evidence_id = match.group(1)
            if not member.isfile() or evidence_id not in by_evidence:
                raise ValueError(f"Preuve R7 invalide dans {revision}: {member.name}")
            evidence = json.load(archive.extractfile(member))
            if not isinstance(evidence, dict) or not isinstance(evidence.get("result"), str):
                raise ValueError(f"Preuve R7 mal formée dans {revision}: {member.name}")
            expected = by_evidence[evidence_id]
            if any(evidence.get(key) != expected[key] for key in (
                "evidence_id", "requirement_id", "test_id"
            )):
                raise ValueError(f"Identifiants incompatibles dans {revision}: {member.name}")
            if evidence["result"] == "passed":
                passed.add(evidence_id)
    return requirements, passed


def find_test_mentions(repo, revisions, test_ids):
    mentions = {revision: set() for revision in revisions}
    output = git(repo, "grep", "-z", "--no-color", "-I", "-i", "-E", "-e", TEST_PATTERN,
                 *mentions, "--", "crates", "apps/gui-renderer/src", allowed=(0, 1))
    offset = 0
    while offset < len(output):
        path_end = output.index(b"\0", offset)
        text_end = output.index(b"\n", path_end)
        revision = output[offset:path_end].split(b":", 1)[0].decode("ascii")
        line = output[path_end + 1:text_end].decode("utf-8", errors="replace")
        ids = {match.upper().replace("_", "-") for match in TEST_ID.findall(line)}
        mentions[revision].update(ids & test_ids)
        offset = text_end + 1
    return mentions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("refs", nargs="+", help="The first ref supplies the R7 catalog and evidence")
    parser.add_argument("--json", type=Path, help="Write the report and exact Git revisions")
    args = parser.parse_args()

    try:
        revisions = {
            ref: git(args.repo, "rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")
            .decode("ascii").strip()
            for ref in args.refs
        }
        base = revisions[args.refs[0]]
        requirements, passed = read_catalog(args.repo, base)
        test_ids = {row["test_id"] for row in requirements}
        mentions = find_test_mentions(args.repo, revisions.values(), test_ids)
        all_mentions = set().union(*mentions.values())
        by_feature = Counter(row["feature_id"] for row in requirements)
        passed_by_feature = Counter(
            row["feature_id"] for row in requirements if row["evidence_id"] in passed
        )
        report = {
            "catalog_revision": base,
            "requirements": len(requirements),
            "accepted_evidence": len(passed),
            "features": {
                feature: {"requirements": count, "accepted_evidence": passed_by_feature[feature]}
                for feature, count in sorted(by_feature.items())
            },
            "refs": {
                ref: {"commit": revision, "test_ids_mentioned": sorted(mentions[revision])}
                for ref, revision in revisions.items()
            },
            "union_test_ids_mentioned": sorted(all_mentions),
        }
        if args.json:
            args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError, KeyError, tarfile.TarError) as error:
        parser.exit(2, f"Relevé R7 impossible. {error}\n")

    print(f"Preuves acceptées sur {args.refs[0]}@{base[:8]}  {len(passed)}/{len(requirements)}")
    for ref, revision in revisions.items():
        print(f"Identifiants de test mentionnés sur {ref}@{revision[:8]}  {len(mentions[revision])}")
    print(f"Union des identifiants de test mentionnés  {len(all_mentions)}/{len(test_ids)}")


if __name__ == "__main__":
    main()
