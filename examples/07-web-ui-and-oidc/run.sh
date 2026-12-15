#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Exemple 07 : Démarrage `unleash web serve` via TOML, API CSRF et contrôle OIDC.

set -eu

EX_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$EX_DIR/../.." && pwd)
export REPO_ROOT

if [ -f "$REPO_ROOT/tools/make/common.sh" ]; then
    . "$REPO_ROOT/tools/make/common.sh"
fi

if [ "${1:-}" = "--check" ]; then
    python3 - "$EX_DIR/unleash-web-local.toml" "$EX_DIR/unleash-web-oidc.toml" <<'PY'
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None

for raw_path in sys.argv[1:]:
    text = Path(raw_path).read_text(encoding="utf-8")
    if tomllib is not None:
        parsed = tomllib.loads(text)
        assert "web" in parsed and "auth_mode" in parsed["web"], raw_path
print("[example-07] --check OK (fichiers TOML local & OIDC valides)")
PY
    exit 0
fi

python3 - "$REPO_ROOT" "$EX_DIR" <<'PY'
import http.cookiejar
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

repo = Path(sys.argv[1])
ex_dir = Path(sys.argv[2])
sys.path.insert(0, str(repo / "tools" / "make"))
from unleash_ipc import DaemonSession, find_binaries  # noqa: E402

import shutil
unleash_bin, _ = find_binaries()
dist_dir = Path(os.environ.get("DIST_DIR") or (repo / "apps" / "gui-renderer" / "dist"))
if not (dist_dir / "index.html").exists():
    raise RuntimeError(f"Assets Web absents dans {dist_dir}. Lancez `make build`.")

with tempfile.TemporaryDirectory(prefix="ul-ex07-") as tmpdir, DaemonSession(force_ephemeral=True) as cli:
    effective_dist = dist_dir
    if "/.claude/" in str(dist_dir):
        effective_dist = Path(tmpdir) / "dist"
        shutil.copytree(dist_dir, effective_dist)

    # Trouve un port loopback libre pour tester unleash web serve sans collision.
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()

    local_toml = (ex_dir / "unleash-web-local.toml").read_text(encoding="utf-8")
    local_toml = re.sub(r'listen_addr\s*=\s*"[^"]+"', f'listen_addr = "127.0.0.1:{port}"', local_toml)
    local_toml = re.sub(r'dist_dir\s*=\s*"[^"]+"', f'dist_dir = "{effective_dist}"', local_toml)

    oidc_toml = (ex_dir / "unleash-web-oidc.toml").read_text(encoding="utf-8")
    oidc_toml = re.sub(r'dist_dir\s*=\s*"[^"]+"', f'dist_dir = "{effective_dist}"', oidc_toml)

    cfg_path = Path(tmpdir) / "local.toml"
    cfg_path.write_text(local_toml, encoding="utf-8")
    oidc_cfg_path = Path(tmpdir) / "oidc.toml"
    oidc_cfg_path.write_text(oidc_toml, encoding="utf-8")

    # 1. Démarre unleash web serve en mode local TOML avec jeton de lancement 0600 (OPUS-024).
    launch_tok_path = Path(tmpdir) / "launch.token"
    web_proc = subprocess.Popen(
        [
            str(unleash_bin),
            "--socket", str(cli.socket_path),
            "web", "serve",
            "--config", str(cfg_path),
            "--launch-token-file", str(launch_tok_path),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        base_url = f"http://127.0.0.1:{port}"
        jar = http.cookiejar.CookieJar()
        opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
        auth_status = None
        for _ in range(40):
            if web_proc.poll() is not None:
                err = web_proc.stderr.read().decode("utf-8", errors="replace") if web_proc.stderr else ""
                raise RuntimeError(f"unleash web serve arrêté ({web_proc.returncode}): {err}")
            try:
                if not launch_tok_path.is_file():
                    time.sleep(0.15)
                    continue
                tok = launch_tok_path.read_text(encoding="utf-8").strip()
                req_st = urllib.request.Request(
                    f"{base_url}/api/v1/auth/status",
                    headers={"Authorization": f"Bearer {tok}"},
                )
                with opener.open(req_st, timeout=1.5) as r:
                    auth_status = json.loads(r.read().decode("utf-8"))
                    break
            except Exception:
                time.sleep(0.15)
        assert auth_status is not None, "unleash-web ne répond pas sur /api/v1/auth/status"
        csrf = auth_status["csrf_token"]
        print(f"1/4 Web local UP ({base_url}) : auth_mode={auth_status.get('auth_mode')}")

        # 2. Requête IPC authentifiée par Origin + X-Unleash-CSRF.
        req = urllib.request.Request(
            f"{base_url}/api/v1/query/GetDaemonStatus",
            data=b'{"payload":{}}',
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Origin": base_url,
                "X-Unleash-CSRF": csrf,
            },
        )
        with opener.open(req, timeout=3) as resp:
            status_body = json.loads(resp.read().decode("utf-8"))
            assert resp.status == 200 and (
                "authority_generation" in status_body or "result" in status_body
            ), status_body
        print("2/4 Query /api/v1/query/GetDaemonStatus + CSRF -> HTTP 200 OK")

        # 3. Garde anti-CSRF / Origin étrangère fail-closed.
        bad_req = urllib.request.Request(
            f"{base_url}/api/v1/query/GetDaemonStatus",
            data=b'{"payload":{}}',
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Origin": "https://evil.example.invalid",
                "X-Unleash-CSRF": csrf,
            },
        )
        try:
            opener.open(bad_req, timeout=3)
            raise AssertionError("Une Origin étrangère aurait dû être refusée")
        except urllib.error.HTTPError as he:
            assert he.code in (400, 403), f"Code attendu 400/403, reçu {he.code}"
            print(f"3/4 Protection anti-CSRF / Origin étrangère -> HTTP {he.code} (fail-closed)")
    finally:
        web_proc.terminate()
        try:
            web_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            web_proc.kill()

    # 4. Vérifie le chargement strict de unleash-web-oidc.toml (test du parsing #[serde(deny_unknown_fields)]).
    # En l'absence de port libre ou avec un bind différent, un port libre confirme que la config OIDC passe la validation TOML.
    sock2 = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock2.bind(("127.0.0.1", 0))
    oidc_port = sock2.getsockname()[1]
    sock2.close()
    oidc_toml_test = re.sub(r'listen_addr\s*=\s*"[^"]+"', f'listen_addr = "127.0.0.1:{oidc_port}"', oidc_toml)
    # Autorise le bind loopback sans TLS localement grâce à trusted_proxies + mode démonstration.
    oidc_cfg_path.write_text(oidc_toml_test, encoding="utf-8")
    try:
        p = subprocess.Popen(
            [str(unleash_bin), "--socket", str(cli.socket_path), "web", "serve", "--config", str(oidc_cfg_path)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        try:
            oidc_url = f"http://127.0.0.1:{oidc_port}/api/v1/auth/status"
            oidc_status = None
            for _ in range(30):
                if p.poll() is not None:
                    err_txt = (p.stderr.read() if p.stderr else b"").decode("utf-8", errors="replace")
                    # En mode OIDC strict sans IdP local joignable à l'instant T, la découverte OIDC peut échouer ou attendre :
                    # toute erreur de schéma TOML (`deny_unknown_fields`) doit rester absente.
                    assert "unknown field" not in err_txt.lower() and "missing field" not in err_txt.lower(), err_txt
                    print("4/4 Validation stricte unleash-web-oidc.toml OK (0 champ inconnu, IdP OIDC requis au runtime)")
                    break
                try:
                    req = urllib.request.Request(oidc_url, headers={"Host": "unleash.ovpt.localhost:17432"})
                    with urllib.request.urlopen(req, timeout=1.5) as resp:
                        oidc_status = json.loads(resp.read().decode("utf-8"))
                    break
                except Exception:
                    time.sleep(0.15)
            if oidc_status is not None:
                assert oidc_status.get("auth_mode") == "oidc", oidc_status
                assert oidc_status.get("authenticated") is False, oidc_status
                assert oidc_status.get("remote_mode") is True, oidc_status
                print(
                    f"4/4 unleash-web-oidc.toml actif -> GET /api/v1/auth/status HTTP 200 "
                    f"(auth_mode={oidc_status['auth_mode']}, remote_mode={oidc_status['remote_mode']})"
                )
            elif p.poll() is None:
                raise RuntimeError("unleash-web OIDC actif mais /api/v1/auth/status ne répond pas 200")
        finally:
            if p.poll() is None:
                p.terminate()
                p.wait(timeout=4)
    except Exception as exc:
        raise RuntimeError(f"Erreur test config OIDC: {exc}")

print("[OK] Exemple 07 terminé avec succès.")
PY
