#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Verify the full 6-group Quick Test Pack & cross-organization isolation
against real OIDC PKCE S256 Keycloak + live Unleash instances (`--env local|dev|qa`).

Security invariants:
- Real OIDC Authorization Code + PKCE S256 (zero mock).
- Strict TLS hostname + CA/leaf verification (never disables cert validation).
- Zero secret, password, cookie, or token printed to stdout/stderr (`INV-052`).
"""

from __future__ import annotations

import argparse
import json
import sys
import urllib.request
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from setup_quick_test_pack import (  # noqa: E402
    DEFAULT_CERT_EXPORT,
    DEFAULT_OVTP_OPS,
    make_opener,
    make_strict_ssl_context,
    oidc_login,
    oidc_logout,
    query_op,
    req_raw,
)
from verify_k8s_unleash import run_keycloak_oidc_login  # noqa: E402


def load_users_map(handoff_path: Path) -> dict[str, dict[str, Any]]:
    if not handoff_path.is_file():
        raise SystemExit(f"Missing handoff.json: {handoff_path}")
    data = json.loads(handoff_path.read_text(encoding="utf-8"))
    users = {
        u["username"]: u
        for u in data.get("test_users", [])
        if isinstance(u, dict) and u.get("username") and u.get("password")
    }
    return users


def extract_project_names(raw: Any) -> set[str]:
    if isinstance(raw, list):
        items = raw
    elif isinstance(raw, dict):
        items = raw.get("projects") or raw.get("items") or []
    else:
        items = []
    return {str(p.get("name")) for p in items if isinstance(p, dict) and p.get("name")}


def extract_profile_labels(raw: Any) -> set[str]:
    profiles = (raw or {}).get("profiles") or []
    labels: set[str] = set()
    for p in profiles:
        if not isinstance(p, dict) or p.get("subject_status") is not None:
            continue
        lbl = (p.get("extra_headers") or {}).get("X-Unleash-Profile-Label")
        if lbl:
            labels.add(str(lbl))
    return labels


def assert_oidc_denied_403(
    *,
    ssl_ctx,
    host_ip_map: dict[str, str],
    web_base: str,
    sso_issuer: str,
    username: str,
    password: str,
    desc: str,
) -> None:
    opener, jar = make_opener(ssl_ctx, host_ip_map)
    st_cb, hdrs_cb, _, _, _ = run_keycloak_oidc_login(
        opener, jar, web_base, sso_issuer, username, password
    )
    assert st_cb == 403, f"[{desc}] Expected HTTP 403 for {username} at {web_base}, got {st_cb}"
    issued_sessions = [
        sc
        for sc in (hdrs_cb.get_all("Set-Cookie") or [])
        if sc.startswith("__Host-unleash_session=") and "Max-Age=0" not in sc
    ]
    assert not issued_sessions, f"[{desc}] {username} unexpectedly received session cookie on 403!"
    assert not any(c.name == "__Host-unleash_session" for c in jar), (
        f"[{desc}] CookieJar unexpectedly contains __Host-unleash_session for {username}"
    )
    st_s, _, body_s = req_raw(opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st_s == 200 and json.loads(body_s.decode("utf-8")).get("authenticated") is False, (
        f"[{desc}] {username} must remain unauthenticated after 403"
    )
    st_api, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers={
            "Origin": web_base,
            "Sec-Fetch-Site": "same-origin",
            "Content-Type": "application/json",
        },
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_api == 401, f"[{desc}] Unauthenticated API call after 403 expected 401, got {st_api}"


def assert_login_and_revocation(
    *,
    ssl_ctx,
    host_ip_map: dict[str, str],
    web_base: str,
    sso_issuer: str,
    username: str,
    password: str,
    expected_projects_sub: list[str],
    forbidden_projects_sub: list[str],
    expected_profile_prefix_count: int,
    label: str,
) -> None:
    opener, auth_headers = oidc_login(ssl_ctx, host_ip_map, web_base, sso_issuer, username, password)
    projects = extract_project_names(query_op(opener, web_base, auth_headers, "ListProjects"))
    profiles = extract_profile_labels(query_op(opener, web_base, auth_headers, "ListProviderProfiles"))

    for needle in expected_projects_sub:
        assert any(needle in name for name in projects), (
            f"[{label}] user={username} missing project matching {needle!r}; found={sorted(projects)}"
        )
    for bad in forbidden_projects_sub:
        assert not any(bad in name for name in projects), (
            f"[{label}] ISOLATION BREACH: user={username} saw forbidden project matching {bad!r}!"
        )
    assert len(profiles) >= expected_profile_prefix_count, (
        f"[{label}] user={username} expected >= {expected_profile_prefix_count} ADR-28 profiles, got {sorted(profiles)}"
    )
    for req_lbl in ("Google Gemini (Cloud)", "Ollama Local (Loopback)", "vLLM Auto-Heberge (Prive)"):
        assert any(p.startswith(req_lbl) for p in profiles), (
            f"[{label}] user={username} missing ADR-28 profile {req_lbl!r}; found={sorted(profiles)}"
        )

    # Logout and assert old session cookie/csrf immediately revoked -> 401
    oidc_logout(opener, web_base, auth_headers)
    st_after, _, body_after = req_raw(opener, "GET", f"{web_base}/api/v1/auth/status")
    assert st_after == 200 and json.loads(body_after.decode("utf-8")).get("authenticated") is False, (
        f"[{label}] Post-logout status still authenticated for {username}"
    )
    st_revoked, _, _ = req_raw(
        opener,
        "POST",
        f"{web_base}/api/v1/query/ListProjects",
        headers=auth_headers,
        body=b'{"project_id":null,"payload":{}}',
    )
    assert st_revoked == 401, (
        f"[{label}] Revoked session expected 401 for {username}, got {st_revoked}"
    )
    print(f"  [PASS] {label}: login `{username}` + projects/profiles + logout/401 OK")


def verify_local(ovtp_ops: Path, cert_export: Path) -> None:
    print("=== Verifying Quick Test Pack (--env local) ===")
    handoff_path = ovtp_ops / ".state" / "clients" / "unleash" / "handoff.json"
    users = load_users_map(handoff_path)
    ssl_ctx = make_strict_ssl_context(ovtp_ops / ".state" / "public" / "ca.crt", cert_export)
    host_ip_map = {
        "unleash.ovpt.localhost": "127.0.0.1",
        "unleash-a.ovpt.localhost": "127.0.0.1",
        "unleash-b.ovpt.localhost": "127.0.0.1",
        "sso.ovpt.test": "127.0.0.1",
    }
    issuer = "https://sso.ovpt.test:18440/realms/unleash"
    base_main = "https://unleash.ovpt.localhost:17432"
    base_a = "https://unleash-a.ovpt.localhost:17434"
    base_b = "https://unleash-b.ovpt.localhost:17435"

    passed = 0
    # 1. Positive logins & isolated data checks across Principale, A, B
    assert_login_and_revocation(
        ssl_ctx=ssl_ctx,
        host_ip_map=host_ip_map,
        web_base=base_main,
        sso_issuer=issuer,
        username="admin",
        password=users["admin"]["password"],
        expected_projects_sub=["[Individuel] Espace Personnel Unleash", "[Plateforme] Supervision Globale"],
        forbidden_projects_sub=["Astérive", "Béryl"],
        expected_profile_prefix_count=3,
        label="local:principal(:17432)",
    )
    passed += 1
    assert_login_and_revocation(
        ssl_ctx=ssl_ctx,
        host_ip_map=host_ip_map,
        web_base=base_a,
        sso_issuer=issuer,
        username="admin",
        password=users["admin"]["password"],
        expected_projects_sub=["[Entreprise A] Astérive"],
        forbidden_projects_sub=["Béryl", "[Individuel]"],
        expected_profile_prefix_count=3,
        label="local:entreprise-a(:17434)",
    )
    passed += 1
    assert_login_and_revocation(
        ssl_ctx=ssl_ctx,
        host_ip_map=host_ip_map,
        web_base=base_b,
        sso_issuer=issuer,
        username="admin",
        password=users["admin"]["password"],
        expected_projects_sub=["[Entreprise B] Béryl"],
        forbidden_projects_sub=["Astérive", "[Individuel]"],
        expected_profile_prefix_count=3,
        label="local:entreprise-b(:17435)",
    )
    passed += 1

    for uname in ("admin-entreprise-a", "user1-a"):
        assert_login_and_revocation(
            ssl_ctx=ssl_ctx,
            host_ip_map=host_ip_map,
            web_base=base_a,
            sso_issuer=issuer,
            username=uname,
            password=users[uname]["password"],
            expected_projects_sub=["[Entreprise A] Astérive"],
            forbidden_projects_sub=["Béryl", "[Individuel]"],
            expected_profile_prefix_count=3,
            label="local:entreprise-a(:17434)",
        )
        passed += 1

    for uname in ("admin-entreprise-b", "user1-b"):
        assert_login_and_revocation(
            ssl_ctx=ssl_ctx,
            host_ip_map=host_ip_map,
            web_base=base_b,
            sso_issuer=issuer,
            username=uname,
            password=users[uname]["password"],
            expected_projects_sub=["[Entreprise B] Béryl"],
            forbidden_projects_sub=["Astérive", "[Individuel]"],
            expected_profile_prefix_count=3,
            label="local:entreprise-b(:17435)",
        )
        passed += 1

    assert_login_and_revocation(
        ssl_ctx=ssl_ctx,
        host_ip_map=host_ip_map,
        web_base=base_main,
        sso_issuer=issuer,
        username="user1",
        password=users["user1"]["password"],
        expected_projects_sub=["[Individuel] Espace Personnel Unleash"],
        forbidden_projects_sub=["Astérive", "Béryl"],
        expected_profile_prefix_count=3,
        label="local:principal(:17432)",
    )
    passed += 1

    # 2. Cross-tenant & individual fail-closed 403 checks
    negative_matrix = [
        (base_a, "local:entreprise-a", ("admin-entreprise-b", "user1-b", "user1", "user5-a", "user5-b", "user5")),
        (base_b, "local:entreprise-b", ("admin-entreprise-a", "user1-a", "user1", "user5-a", "user5-b", "user5")),
        (base_main, "local:principal", ("user5-a", "user5-b", "user5")),
    ]
    for base, lbl, denied_users in negative_matrix:
        for uname in denied_users:
            assert_oidc_denied_403(
                ssl_ctx=ssl_ctx,
                host_ip_map=host_ip_map,
                web_base=base,
                sso_issuer=issuer,
                username=uname,
                password=users[uname]["password"],
                desc=f"{lbl}:{uname}",
            )
            passed += 1
            print(f"  [PASS] {lbl}: `{uname}` fail-closed refused (403, 0 cookie, API 401)")

    if passed != 23:
        raise SystemExit(f"Quick Test Pack (--env local) {passed}/23 contrôles exécutés")
    print(f"=== Quick Test Pack (--env local) {passed}/23 PASS ===")


def verify_k8s(env_name: str, ovtp_ops: Path) -> None:
    print(f"=== Verifying Quick Test Pack (--env {env_name}) ===")
    lb_ip = "192.168.1.215" if env_name == "dev" else "192.168.1.230"
    handoff_path = ovtp_ops / ".state" / f"k8s-{env_name}" / "clients" / "unleash" / "handoff.json"
    users = load_users_map(handoff_path)
    ca_cert = Path.home() / "homelab-k8s" / "config" / env_name / "ca" / f"homelab-{env_name}-ca.crt"
    ssl_ctx = make_strict_ssl_context(ca_cert)
    web_host = f"unleash.{env_name}.k8s.home.arpa"
    sso_host = f"sso.{env_name}.k8s.home.arpa"
    host_ip_map = {web_host: lb_ip, sso_host: lb_ip}
    web_base = f"https://{web_host}"
    issuer = f"https://{sso_host}/realms/unleash"

    for uname in ("admin", "admin-entreprise-a", "user1-a", "admin-entreprise-b", "user1-b", "user1"):
        assert_login_and_revocation(
            ssl_ctx=ssl_ctx,
            host_ip_map=host_ip_map,
            web_base=web_base,
            sso_issuer=issuer,
            username=uname,
            password=users[uname]["password"],
            expected_projects_sub=[
                "[Unleash] Supervision Plateforme",
                "[Entreprise A] Astérive — Démonstration",
                "[Entreprise B] Béryl — Démonstration",
            ],
            forbidden_projects_sub=[],
            expected_profile_prefix_count=3,
            label=f"k8s:{env_name}",
        )

    for uname in ("user5-a", "user5-b", "user5"):
        assert_oidc_denied_403(
            ssl_ctx=ssl_ctx,
            host_ip_map=host_ip_map,
            web_base=web_base,
            sso_issuer=issuer,
            username=uname,
            password=users[uname]["password"],
            desc=f"k8s:{env_name}:{uname}",
        )
        print(f"  [PASS] k8s:{env_name}: `{uname}` fail-closed refused (403, 0 cookie, API 401)")

    print(f"=== Quick Test Pack (--env {env_name}) 100 % PASS ===")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env", choices=("local", "dev", "qa", "all"), default="local")
    parser.add_argument("--ovtp-ops", type=Path, default=DEFAULT_OVTP_OPS)
    parser.add_argument("--cert-export", type=Path, default=DEFAULT_CERT_EXPORT)
    args = parser.parse_args()

    if args.env in ("local", "all"):
        verify_local(args.ovtp_ops, args.cert_export)
    if args.env in ("dev", "all"):
        verify_k8s("dev", args.ovtp_ops)
    if args.env in ("qa", "all"):
        verify_k8s("qa", args.ovtp_ops)
    return 0


if __name__ == "__main__":
    sys.exit(main())
