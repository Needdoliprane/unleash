#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate `/Volumes/personal_folder/Unleash/QUICK_TEST.local.md` (mode 0600, gitignored)
strictly from the three `ovtp-ops` Unleash `handoff.json` files (Local, K8s DEV, K8s QA).

Security invariants:
- Refuses to write unless `.gitignore` ignores `QUICK_TEST.local.md`.
- Creates/overwrites target with umask 0077 and `chmod 0600`.
- Never prints any password, token, or secret to stdout/stderr (`INV-052`).
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path
from typing import Any

DEFAULT_REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OVTP_OPS = Path("/Volumes/personal_folder/ovtp-ops")

ORDERED_18_USERS = (
    "admin",
    "admin-entreprise-a",
    "user1-a",
    "user2-a",
    "user3-a",
    "user4-a",
    "user5-a",
    "admin-entreprise-b",
    "user1-b",
    "user2-b",
    "user3-b",
    "user4-b",
    "user5-b",
    "user1",
    "user2",
    "user3",
    "user4",
    "user5",
)


def expected_access_for_user(username: str, roles: list[str], env_name: str) -> str:
    if username == "admin":
        if env_name == "local":
            return "Principale (`:17432`) + Entreprise A (`:17434`) + Entreprise B (`:17435`)"
        return "Accès complet supervision & démonstration (DEV/QA)"
    if username in ("user5-a", "user5-b", "user5"):
        return "REFUSÉ `403 Forbidden` partout (compte restreint `unleash-viewer` sans accès opérateur)"
    if username.endswith("-a"):
        if env_name == "local":
            return "Entreprise A (`:17434`) OK ; Entreprise B (`:17435`) REFUSÉ `403`"
        return f"Accès K8s {env_name.upper()} OK (démonstration Entreprise A)"
    if username.endswith("-b"):
        if env_name == "local":
            return "Entreprise B (`:17435`) OK ; Entreprise A (`:17434`) REFUSÉ `403`"
        return f"Accès K8s {env_name.upper()} OK (démonstration Entreprise B)"
    if env_name == "local":
        return "Principale (`:17432`) OK ; Entreprise A (`:17434`) & B (`:17435`) REFUSÉ `403`"
    return f"Accès K8s {env_name.upper()} OK (espace individuel)"


def load_env_users(handoff_path: Path, env_name: str) -> tuple[dict[str, Any], list[dict[str, str]]]:
    if not handoff_path.is_file():
        raise SystemExit(f"Missing handoff.json for env={env_name}: {handoff_path}")
    data = json.loads(handoff_path.read_text(encoding="utf-8"))
    by_name = {
        u["username"]: u
        for u in data.get("test_users", [])
        if isinstance(u, dict) and u.get("username")
    }
    rows: list[dict[str, str]] = []
    for uname in ORDERED_18_USERS:
        entry = by_name.get(uname)
        if not entry or not entry.get("password"):
            raise SystemExit(f"Missing account or password for {uname!r} in {handoff_path}")
        roles = list((entry.get("clientRoles") or {}).get("unleash-web") or [])
        rows.append(
            {
                "username": uname,
                "password": str(entry["password"]),
                "roles": ", ".join(f"`{r}`" for r in roles) if roles else "_(aucun)_",
                "org": str(entry.get("company") or entry.get("organization") or "—"),
                "tenant_id": str(entry.get("tenant_id") or "—"),
                "access": expected_access_for_user(uname, roles, env_name),
            }
        )
    return data, rows


def render_table(rows: list[dict[str, str]]) -> list[str]:
    lines = [
        "| Utilisateur | Mot de passe | Rôles client `unleash-web` | Entreprise / Organisation | Accès attendu |",
        "| --- | --- | --- | --- | --- |",
    ]
    for r in rows:
        lines.append(
            f"| `{r['username']}` | `{r['password']}` | {r['roles']} | {r['org']} | {r['access']} |"
        )
    return lines


def build_markdown(
    local_data: dict[str, Any],
    local_rows: list[dict[str, str]],
    dev_data: dict[str, Any],
    dev_rows: list[dict[str, str]],
    qa_data: dict[str, Any],
    qa_rows: list[dict[str, str]],
) -> str:
    lines: list[str] = [
        "# OVPT Unleash — Guide Local de Test Rapide & Identifiants (CONFIDENTIEL · `0600` · Hors Git)",
        "",
        "> **AVERTISSEMENT SÉCURITÉ (`INV-052`)** : Ce fichier contient les mots de passe des 3 environnements (`local`, `k8s-dev`, `k8s-qa`).",
        "> Il est strictement ignoré par `.gitignore`, conservé en mode POSIX `0600`, et ne doit **jamais** être commité, copié ni partagé.",
        "> Chaque environnement possède des mots de passe distincts (`Local != DEV != QA`).",
        "",
        "## 1. URLs actives & Certificats CA",
        "",
        "| Environnement | Surface | URL active | Notes / Réseau |",
        "| --- | --- | --- | --- |",
        "| Docker Local | Principale / Supervision & Individuel | `https://unleash.ovpt.localhost:17432` | `unleashd` isolé `network_mode: none` (`INV-032`) |",
        "| Docker Local | Entreprise A (Astérive Instruments) | `https://unleash-a.ovpt.localhost:17434` | `unleashd-a` dédié `network_mode: none` + ledger A |",
        "| Docker Local | Entreprise B (Béryl Conseil) | `https://unleash-b.ovpt.localhost:17435` | `unleashd-b` dédié `network_mode: none` + ledger B |",
        "| Docker Local | Keycloak SSO public (realm `unleash`) | `https://sso.ovpt.test:18440/realms/unleash` | `ovtp-ops-sso-proxy-1` (`127.0.0.1:18440`) |",
        "| Docker Local | Console Admin Keycloak (loopback) | `https://sso.ovpt.test:18441/admin/` | `ovtp-ops-sso-admin-1` (`127.0.0.1:18441`) |",
        "| K8s DEV (`--context dev`) | Unleash Web | `https://unleash.dev.k8s.home.arpa` | MetalLB `192.168.1.215`, namespace `unleash` |",
        "| K8s DEV (`--context dev`) | Keycloak OIDC (realm `unleash`) | `https://sso.dev.k8s.home.arpa/realms/unleash` | Issuer `" + str(dev_data.get("issuer", "")) + "` |",
        "| K8s QA (`--context qa`) | Unleash Web | `https://unleash.qa.k8s.home.arpa` | MetalLB `192.168.1.230`, namespace `unleash` |",
        "| K8s QA (`--context qa`) | Keycloak OIDC (realm `unleash`) | `https://sso.qa.k8s.home.arpa/realms/unleash` | Issuer `" + str(qa_data.get("issuer", "")) + "` |",
        "",
        "### Rappel `/etc/hosts` & CA publiques",
        "",
        "- **Entrées `/etc/hosts` recommandées pour navigateur macOS** :",
        "  ```text",
        "  127.0.0.1      sso.ovpt.test unleash.ovpt.localhost unleash-a.ovpt.localhost unleash-b.ovpt.localhost",
        "  192.168.1.215  unleash.dev.k8s.home.arpa sso.dev.k8s.home.arpa",
        "  192.168.1.230  unleash.qa.k8s.home.arpa sso.qa.k8s.home.arpa",
        "  ```",
        "- **Autorités de certification publiques (jamais de clé privée CA)** :",
        "  - Keycloak Local : `/Volumes/personal_folder/ovtp-ops/.state/public/ca.crt`",
        "  - Certificat feuille proxy TLS Local (`:17432`, `:17434`, `:17435`) : `/tmp/unleash-e2e-certs/proxy.crt`",
        "  - CA K8s DEV : `~/homelab-k8s/config/dev/ca/homelab-dev-ca.crt`",
        "  - CA K8s QA : `~/homelab-k8s/config/qa/ca/homelab-qa-ca.crt`",
        "",
        "## 2. Identifiants — Docker Local (`:17432` / `:17434` / `:17435`)",
        "",
        *render_table(local_rows),
        "",
        "## 3. Identifiants — K8s DEV (`https://unleash.dev.k8s.home.arpa`)",
        "",
        *render_table(dev_rows),
        "",
        "## 4. Identifiants — K8s QA (`https://unleash.qa.k8s.home.arpa`)",
        "",
        *render_table(qa_rows),
        "",
        "> **Comptes automatisés préservés** : `unleash-operator` (`[\"unleash-operator\"]`) et `unleash-viewer` (`[]`) restent intacts dans Keycloak et `.state/{,k8s-dev/,k8s-qa/}clients/unleash/handoff.json` pour les suites automatisées existantes (`run_ovtp_ops_e2e.py`, `verify_k8s_unleash.py`, Playwright).",
        "",
        "## 5. Scénario de test rapide guidé (5–10 min)",
        "",
        "### Commandes Docker Compose locales",
        "",
        "```sh",
        "# Préparer / démarrer les 2 piles locales (9/9 conteneurs healthy) + amorcer Local/DEV/QA",
        "python3 -B tools/e2e/setup_quick_test_pack.py",
        "",
        "# État des conteneurs (Principale :17432 + Entreprise A :17434 + Entreprise B :17435)",
        "docker compose -f deploy/web/compose.ovtp-ops.yaml ps",
        "docker compose -f deploy/web/compose.ovtp-ops.tenants.yaml ps",
        "",
        "# Journaux (zéro secret loggé)",
        "docker compose -f deploy/web/compose.ovtp-ops.yaml logs --tail=50",
        "docker compose -f deploy/web/compose.ovtp-ops.tenants.yaml logs --tail=50",
        "",
        "# Arrêt propre (optionnel)",
        "docker compose -f deploy/web/compose.ovtp-ops.tenants.yaml down",
        "docker compose -f deploy/web/compose.ovtp-ops.yaml down",
        "```",
        "",
        "### Les 5 parcours guidés",
        "",
        "1. **Admin global (`admin`)** : se connecter via SSO OIDC sur la Principale (`https://unleash.ovpt.localhost:17432`), puis vérifier l'accès également autorisé sur Entreprise A (`:17434`) et Entreprise B (`:17435`). Vérifier dans Paramètres > Modèles IA la présence des 3 profils ADR-28 prêts (`Google Gemini (Cloud)`, `Ollama Local (Loopback)`, `vLLM Auto-Heberge (Prive)`).",
        "2. **Parcours métier Entreprise A (`admin-entreprise-a` puis `user1-a`)** : ouvrir `https://unleash-a.ovpt.localhost:17434`, se connecter avec `admin-entreprise-a` puis `user1-a`. Vérifier les projets dédiés `[Entreprise A] Astérive — Plateforme Industrielle` et `[Entreprise A] Astérive — Veille R&D` ainsi que les 3 profils ADR-28 Astérive.",
        "3. **Preuve d'isolation croisée A ↔ B (`INV-032`)** : tenter une connexion sur Entreprise A (`:17434`) avec `admin-entreprise-b` ou `user1-b` → **refus fail-closed `403 Forbidden`** (aucun cookie de session émis). Ouvrir Entreprise B (`https://unleash-b.ovpt.localhost:17435`) avec `admin-entreprise-b` / `user1-b` → projets `[Entreprise B] Béryl — …` seuls visibles (zéro donnée Astérive). Tenter `:17435` avec `admin-entreprise-a` / `user1-a` → **refus `403 Forbidden`**.",
        "4. **Parcours individuel & profils restreints** : se connecter avec `user1` sur la Principale (`:17432`) → accès autorisé (`[Individuel] Espace Personnel Unleash`) ; tenter `:17434` et `:17435` avec `user1` → **refus `403 Forbidden`**. Tenter la connexion avec `user5-a`, `user5-b` ou `user5` sur Principale, A, B, DEV et QA → **refus `403 Forbidden` partout** (`unleash-viewer` sans rôle opérateur).",
        "5. **Déconnexion & révocation de session (`401`)** : cliquer « Se déconnecter » (`POST /api/v1/auth/logout`), vérifier la redirection vers la porte OIDC (`authenticated: false`) et confirmer qu'un appel API avec l'ancien cookie de session retourne **`401 Unauthorized`**.",
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=DEFAULT_REPO_ROOT)
    parser.add_argument("--ovtp-ops", type=Path, default=DEFAULT_OVTP_OPS)
    parser.add_argument("--output", type=Path, default=Path("/Volumes/personal_folder/Unleash/QUICK_TEST.local.md"))
    args = parser.parse_args()

    gitignore = args.repo_root.resolve() / ".gitignore"
    if not gitignore.is_file() or "QUICK_TEST.local.md" not in gitignore.read_text(encoding="utf-8").splitlines():
        raise SystemExit(
            f"Refus fail-closed : {gitignore} doit contenir 'QUICK_TEST.local.md' avant création du fichier."
        )

    local_data, local_rows = load_env_users(args.ovtp_ops / ".state" / "clients" / "unleash" / "handoff.json", "local")
    dev_data, dev_rows = load_env_users(args.ovtp_ops / ".state" / "k8s-dev" / "clients" / "unleash" / "handoff.json", "dev")
    qa_data, qa_rows = load_env_users(args.ovtp_ops / ".state" / "k8s-qa" / "clients" / "unleash" / "handoff.json", "qa")

    # Cross-check password isolation before writing
    pw_local = {r["password"] for r in local_rows}
    pw_dev = {r["password"] for r in dev_rows}
    pw_qa = {r["password"] for r in qa_rows}
    if not (pw_local.isdisjoint(pw_dev) and pw_local.isdisjoint(pw_qa) and pw_dev.isdisjoint(pw_qa)):
        raise SystemExit("SECURITY VIOLATION: password reuse detected across Local/DEV/QA!")

    content = build_markdown(local_data, local_rows, dev_data, dev_rows, qa_data, qa_rows)
    os.umask(0o077)
    out = args.output
    out.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(content)
    os.chmod(out, 0o600)

    print(
        f"[doc] Generated {out} (mode=0600, 18 accounts x 3 environments, 0 secrets printed to stdout)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
