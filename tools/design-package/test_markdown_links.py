# SPDX-License-Identifier: Apache-2.0
"""Liens locaux simples des documents Markdown suivis, y compris hors dossier."""

from pathlib import Path
import re
import subprocess
from unittest import TestCase
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[2]


class LocalLinkTests(TestCase):
    def test_tracked_documents_resolve_in_the_checkout(self):
        names = subprocess.check_output(
            ["git", "ls-files", "-z", "--", "*.md"], cwd=ROOT
        ).decode().split("\0")
        documents = {}
        for name in filter(None, names):
            path = ROOT / name
            if not path.is_symlink():
                documents[path] = re.sub(
                    r"(?ms)^ *(?:```|~~~).*?^ *(?:```|~~~) *$", "", path.read_text(encoding="utf-8")
                )
        headings = {
            path: {
                re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-")
                for title in re.findall(r"(?m)^#{1,6} +(.+)$", body)
            }
            for path, body in documents.items()
        }
        missing = []
        for source, body in documents.items():
            for href in re.findall(r'\]\(<?([^\s>)]+)>?(?: +"[^"]*")?\)', body):
                url = urlsplit(href)
                if url.scheme or url.netloc or "`" in href or "<" in href:
                    continue
                target = (source.parent / unquote(url.path)).resolve() if url.path else source
                if not target.is_relative_to(ROOT):
                    continue
                if not target.exists() or (
                    url.fragment and target in headings
                    and unquote(url.fragment) not in headings[target]
                ):
                    missing.append((str(source.relative_to(ROOT)), href))
        self.assertEqual(len(missing), 0, missing[:6])
