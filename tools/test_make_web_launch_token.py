# SPDX-License-Identifier: Apache-2.0
"""OPUS-024 : `make up` / `make quickstart` lancent unleash-web en `none` loopback avec un jeton
de lancement 0600 (frontière « même UID » du daemon) et le smoke check exige une session réelle."""

import re
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
DAEMON_SH = REPO_ROOT / "tools" / "make" / "daemon.sh"
COMMON_SH = REPO_ROOT / "tools" / "make" / "common.sh"


class MakeWebLaunchTokenTest(unittest.TestCase):
    def _contains(self, needle: str, text: str) -> None:
        self.assertTrue(needle in text, f"motif absent : {needle!r}")

    def test_web_serve_receives_private_launch_token_file(self) -> None:
        common = COMMON_SH.read_text(encoding="utf-8")
        daemon = DAEMON_SH.read_text(encoding="utf-8")
        self.assertTrue(
            re.search(r'WEB_LAUNCH_TOKEN_FILE="\$RUNTIME_DIR/[^"/]+"', common),
            "WEB_LAUNCH_TOKEN_FILE doit vivre dans RUNTIME_DIR (0700)",
        )
        serve = re.search(r"web serve \\\n(?:[^\n]*\\\n)*[^\n]*\n", daemon)
        self.assertIsNotNone(serve, "appel `unleash web serve` introuvable dans daemon.sh")
        self._contains("--auth-mode none", serve.group(0))
        self._contains('--launch-token-file "$WEB_LAUNCH_TOKEN_FILE"', serve.group(0))

    def test_quickstart_smoke_requires_authenticated_session(self) -> None:
        daemon = DAEMON_SH.read_text(encoding="utf-8")
        self._contains('"Authorization": f"Bearer {tok}"', daemon)
        self._contains('body.get("authenticated") is True', daemon)

    def test_down_removes_launch_token(self) -> None:
        daemon = DAEMON_SH.read_text(encoding="utf-8")
        down = re.search(r"cmd_down\(\) \{\n(?:[^\n]*\n){1,3}", daemon)
        self.assertIsNotNone(down)
        self._contains('rm -f "$WEB_LAUNCH_TOKEN_FILE"', down.group(0))


if __name__ == "__main__":
    unittest.main()
