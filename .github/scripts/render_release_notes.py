#!/usr/bin/env python3
"""OVPT Canonical Zero-AI Release Renderer (ovpt.release.v1 · v1.1 CalVer vYY.MM.DD.FIX).

Strict Python 3 stdlib only. Identical SHA-256 across all 7 OVPT repositories.
Generates:
  - release-notes-<tag>.md (standardized Markdown GitHub Release body)
  - release-manifest-<tag>.json (machine-readable receipt for Airgap/Ops/Automation)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Any

CALVER_TAG_RE = re.compile(
    r"^v[0-9]{2}\.(?:0[1-9]|1[0-2])\.(?:0[1-9]|[12][0-9]|3[01])\.[0-9]+(?:-[0-9A-Za-z.-]+)?$"
)
LEGACY_SEMVER_TAG_RE = re.compile(
    r"^v[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$"
)
VALID_RELEASE_TAG_RE = CALVER_TAG_RE
ACCEPTED_MANIFEST_SCHEMAS = ("ovpt.release.v1", "ovpt.release-manifest.v1")
CONVENTIONAL_RE = re.compile(
    r"^(?P<type>[a-zA-Z]+)(?:\((?P<scope>[^)]+)\))?(?P<bang>!)?:\s*(?P<desc>.+)$"
)

SECTION_ORDER = [
    ("breaking", "Breaking Changes"),
    ("security", "Sécurité"),
    ("feat", "Nouveautés"),
    ("fix", "Correctifs"),
    ("perf_ux", "Performance, UX & Maintenance"),
    ("other", "Autres changements"),
]


def _run_git(args: list[str], cwd: Path) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(f"git {args[0]} failed ({proc.returncode}): {proc.stderr.strip()}")
    return proc.stdout.strip()


def _valid_calver(tag: str) -> bool:
    if not VALID_RELEASE_TAG_RE.fullmatch(tag):
        return False
    yy, mm, dd, _ = tag[1:].split(".", 3)
    try:
        date(2000 + int(yy), int(mm), int(dd))
    except ValueError:
        return False
    return True


def _is_known_previous_tag(cand: str) -> bool:
    return _valid_calver(cand) or bool(LEGACY_SEMVER_TAG_RE.fullmatch(cand))


def _key(value: str) -> tuple[int, ...]:
    core, _, suffix = value[1:].partition("-")
    parts = tuple(map(int, core.split(".")))
    rc = re.fullmatch(r"rc[.]([0-9]+)", suffix)
    return (*parts, int(not suffix), int(rc[1]) if rc else -1)



def _detect_previous_tag(tag: str, commit_sha: str, repo_dir: Path) -> str:
    out = _run_git(
        ["tag", "--merged", commit_sha, "--sort=-v:refname", "v*"],
        repo_dir,
    )
    target = _key(tag)
    candidates = [s.strip() for s in out.splitlines() if s.strip()]
    earlier = [s for s in candidates if _valid_calver(s) and _key(s) < target]
    if earlier:
        return max(earlier, key=_key)
    return next((s for s in candidates if LEGACY_SEMVER_TAG_RE.fullmatch(s)), "")


def _collect_commits(
    prev_tag: str, commit_sha: str, repo_dir: Path
) -> dict[str, list[str]]:
    buckets: dict[str, list[str]] = {key: [] for key, _ in SECTION_ORDER}
    rev_range = f"{prev_tag}..{commit_sha}" if prev_tag else commit_sha
    raw = _run_git(
        [
            "log",
            "--no-merges",
            "--max-count=250",
            "--format=%H%x1f%s%x1f%b%x1e",
            rev_range,
        ],
        repo_dir,
    )
    if not raw:
        return buckets

    for record in raw.split("\x1e"):
        record = record.strip()
        if not record:
            continue
        parts = record.split("\x1f")
        if len(parts) < 2:
            continue
        full_sha = parts[0].strip()
        subject = parts[1].strip()
        body = parts[2].strip() if len(parts) > 2 else ""
        if not subject:
            continue
        short_sha = full_sha[:8]
        m = CONVENTIONAL_RE.match(subject)
        is_breaking = "BREAKING CHANGE:" in body or (m is not None and bool(m.group("bang")))
        if m:
            ctype = m.group("type").lower()
            scope = m.group("scope")
            desc = m.group("desc").strip()
            prefix = f"**{scope}** : " if scope else ""
            entry = f"- {prefix}{desc} (`{short_sha}`)"
            if is_breaking:
                buckets["breaking"].append(entry)
            if ctype in ("sec", "security") or (scope and "sec" in scope.lower()) or "CVE-" in subject or "CLD-" in subject:
                buckets["security"].append(entry)
            elif ctype == "feat":
                buckets["feat"].append(entry)
            elif ctype == "fix":
                buckets["fix"].append(entry)
            elif ctype in ("perf", "refactor", "style", "ui", "ux", "chore", "ci", "build", "docs", "test"):
                buckets["perf_ux"].append(entry)
            else:
                buckets["other"].append(entry)
        else:
            entry = f"- {subject} (`{short_sha}`)"
            if is_breaking:
                buckets["breaking"].append(entry)
            if "CVE-" in subject or "CLD-" in subject:
                buckets["security"].append(entry)
            else:
                buckets["other"].append(entry)
    return buckets


def _detect_migrations(
    prev_tag: str, commit_sha: str, globs: list[str], repo_dir: Path
) -> list[str]:
    if not globs:
        return []
    if prev_tag:
        raw = _run_git(
            ["diff", "--no-renames", "--name-status", "-z", f"{prev_tag}..{commit_sha}"],
            repo_dir,
        )
        fields = raw.split("\0")[:-1]
        entries = zip(fields[::2], fields[1::2])
    else:
        raw = _run_git(["ls-tree", "-r", "--name-only", "-z", commit_sha], repo_dir)
        entries = (("", name) for name in raw.split("\0")[:-1])

    changed: list[str] = []
    for status, name in entries:
        # Match paths from the repository root, not matching suffixes in examples.
        path = Path("/") / name
        if any(
            path.match("/" + pattern)
            or (pattern.endswith("/**") and name.startswith(pattern[:-2]))
            for pattern in globs
        ):
            changed.append(f"{status} `{name}`" if status else f"`{name}`")
    return sorted(set(changed))


def _load_json(path: str | None, default: Any) -> Any:
    if not path:
        return default
    p = Path(path)
    if not p.is_file():
        return default
    return json.loads(p.read_text(encoding="utf-8"))


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _human_size(size: int) -> str:
    if size < 1024:
        return f"{size} B"
    if size < 1024 * 1024:
        return f"{size / 1024:.1f} KiB"
    return f"{size / (1024 * 1024):.2f} MiB"


def _registry_link(img: dict[str, Any]) -> str:
    registry = str(img.get("registry", "")).lower()
    repo = str(img.get("repository", "")).strip()
    url = str(img.get("url", "")).strip()
    if not url and registry == "dockerhub" and repo:
        url = f"https://hub.docker.com/r/{repo}"
    elif not url and registry == "ghcr" and repo:
        parts = repo.split("/", 1)
        if len(parts) == 2:
            url = f"https://github.com/{parts[0]}/pkgs/container/{parts[1]}"
    label = (
        f"Docker Hub (`{repo}`)"
        if registry == "dockerhub"
        else f"GHCR (`ghcr.io/{repo}`)"
        if registry == "ghcr"
        else f"`{repo}`"
    )
    return f"[{label}]({url})" if url else label


def _full_image_ref(img: dict[str, Any], tag: str) -> str:
    registry = str(img.get("registry", "")).lower()
    repo = str(img.get("repository", "")).strip()
    digest = str(img.get("digest", "")).strip()
    base = f"ghcr.io/{repo}" if registry == "ghcr" else repo
    if digest:
        return f"{base}:{tag}@{digest}"
    return f"{base}:{tag}"


def render(args: argparse.Namespace) -> tuple[str, dict[str, Any]]:
    repo_dir = Path(args.repo_dir).resolve()
    manifest_cfg = _load_json(args.manifest, {})
    if not manifest_cfg:
        raise SystemExit(f"Manifest introuvable ou vide : {args.manifest}")
    manifest_schema = manifest_cfg.get("schema")
    if manifest_schema is not None and manifest_schema not in ACCEPTED_MANIFEST_SCHEMAS:
        raise SystemExit(
            f"Schéma de manifeste non supporté : {manifest_schema!r} "
            f"(attendu : {', '.join(ACCEPTED_MANIFEST_SCHEMAS)})"
        )

    tag = args.tag.strip()
    if not _valid_calver(tag):
        raise SystemExit(
            f"Tag CalVer invalide (attendu vYY.MM.DD.FIX, ex. v26.12.19.0) : {tag!r}"
        )

    commit_sha = args.commit_sha or _run_git(["rev-parse", "HEAD"], repo_dir)
    short_sha = commit_sha[:8]
    if args.previous_tag is not None:
        prev_tag = args.previous_tag.strip()
        if prev_tag and not _is_known_previous_tag(prev_tag):
            raise SystemExit(
                f"Tag précédent invalide (attendu CalVer vYY.MM.DD.FIX ou legacy SemVer vX.Y.Z) : {prev_tag!r}"
            )
    else:
        prev_tag = _detect_previous_tag(tag, commit_sha, repo_dir)
    if prev_tag and _valid_calver(prev_tag) and _key(prev_tag) >= _key(tag):
        raise SystemExit("Tag précédent non antérieur à la version à publier")
    released_at = args.released_at or datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    prerelease = args.prerelease == "true" or (args.prerelease == "auto" and "-" in tag)

    product_name = str(manifest_cfg.get("product_name", manifest_cfg.get("slug", "OVPT")))
    slug = str(manifest_cfg.get("slug", product_name.lower()))
    gh_repo = str(manifest_cfg.get("github_repository", "")).strip()
    profiles = [str(p) for p in manifest_cfg.get("profiles", [])]
    migrations_globs = [str(g) for g in manifest_cfg.get("migrations_globs", [])]

    digests_in = _load_json(args.images_digests, {})
    scout_in = _load_json(args.scout_summary, {})
    deps_in = _load_json(args.deps_audit, {})
    binaries_in = _load_json(args.binaries, [])

    # Merge configured images with observed digests & scout results
    images_out: list[dict[str, Any]] = []
    for cfg_img in manifest_cfg.get("images", []):
        svc = str(cfg_img["service"])
        obs = digests_in.get(svc, {}) if isinstance(digests_in, dict) else {}
        scout = scout_in.get(svc, {}) if isinstance(scout_in, dict) else {}
        crit = int(scout.get("critical", 0))
        high_fix = int(scout.get("high_fixable", 0))
        high_unfix = int(scout.get("high_unfixed", 0))
        med = int(scout.get("medium", 0))
        gate = str(scout.get("gate") or ("PASS" if crit == 0 and high_fix == 0 else "FAIL"))
        digest = str(obs.get("digest", cfg_img.get("digest", ""))).strip()
        platforms = obs.get("platforms") or cfg_img.get("platforms") or ["linux/amd64"]
        registry = str(cfg_img.get("registry", "dockerhub")).lower()
        repo = str(cfg_img.get("repository", "")).strip()
        url = str(cfg_img.get("url", "")).strip()
        if not url and registry == "dockerhub" and repo:
            url = f"https://hub.docker.com/r/{repo}"
        elif not url and registry == "ghcr" and repo and "/" in repo:
            org, pkg = repo.split("/", 1)
            url = f"https://github.com/{org}/pkgs/container/{pkg}"
        images_out.append(
            {
                "service": svc,
                "registry": registry,
                "repository": repo,
                "url": url,
                "reference": _full_image_ref(
                    {"registry": registry, "repository": repo, "digest": digest}, tag
                ),
                "digest": digest,
                "platforms": platforms,
                "scout": {
                    "critical": crit,
                    "high_fixable": high_fix,
                    "high_unfixed": high_unfix,
                    "medium": med,
                    "gate": gate,
                },
            }
        )

    # Scan assets directory if provided
    assets_out: list[dict[str, Any]] = []
    if args.assets_dir and Path(args.assets_dir).is_dir():
        for entry in sorted(Path(args.assets_dir).iterdir(), key=lambda p: p.name):
            if entry.is_file():
                assets_out.append(
                    {
                        "name": entry.name,
                        "sha256": _sha256_file(entry),
                        "size_bytes": entry.stat().st_size,
                    }
                )

    # Global security gate verdict
    deps_crit = int(deps_in.get("critical", 0)) if isinstance(deps_in, dict) else 0
    deps_high_fix = int(deps_in.get("high_fixable", 0)) if isinstance(deps_in, dict) else 0
    deps_high_unfix = int(deps_in.get("high_unfixed", 0)) if isinstance(deps_in, dict) else 0
    deps_med = int(deps_in.get("medium", 0)) if isinstance(deps_in, dict) else 0
    deps_gate = str(
        deps_in.get("gate")
        if isinstance(deps_in, dict) and deps_in.get("gate")
        else ("PASS" if deps_crit == 0 and deps_high_fix == 0 else "FAIL")
    )

    total_crit = deps_crit + sum(i["scout"]["critical"] for i in images_out)
    total_high_fix = deps_high_fix + sum(i["scout"]["high_fixable"] for i in images_out)
    gate_pass = (
        total_crit == 0
        and total_high_fix == 0
        and deps_gate == "PASS"
        and all(i["scout"]["gate"] == "PASS" for i in images_out)
    )

    commits = _collect_commits(prev_tag, commit_sha, repo_dir)
    migrations = _detect_migrations(prev_tag, commit_sha, migrations_globs, repo_dir)

    revision_range = f"{prev_tag}..{commit_sha}" if prev_tag else commit_sha
    history_count = int(_run_git(["rev-list", "--no-merges", "--count", revision_range], repo_dir))
    canal = "Pre-release" if prerelease else "Stable"
    diff_link = (
        f"[diff `{prev_tag}...{tag}`](https://github.com/{gh_repo}/compare/{prev_tag}...{tag})"
        if (prev_tag and gh_repo)
        else f"tag initial `{tag}`"
    )
    ci_part = f" · **Build CI** : [Run]({args.ci_run_url})" if args.ci_run_url else ""

    lines: list[str] = [
        f"# {product_name} — `{tag}`",
        "",
        f"> **Date (UTC)** : `{released_at}` · **Commit** : `{short_sha}` ({diff_link}) · **Canal** : `{canal}`{ci_part}",
    ]
    if profiles:
        lines.append(
            "> **Profils supportés** : " + " · ".join(f"`{p}`" for p in profiles)
        )
    lines.extend(["", "---", "", "## 1. Nouveautés & Changements", ""])

    if history_count > 250:
        lines.extend([
            f"> Historique partiel : 250 sur {history_count} commits hors fusions. "
            f"{history_count - 250} non détaillé(s). Consulter la plage Git complète avant reprise.",
            "",
        ])
    any_commits = False
    for key, heading in SECTION_ORDER:
        items = commits.get(key, [])
        if not items:
            continue
        any_commits = True
        lines.append(f"### {heading}")
        lines.extend(items)
        lines.append("")
    if not any_commits:
        lines.extend(["- Publication de maintenance / re-tag reproductible sans nouveau commit fonctionnel.", ""])
    range_lbl = f"`{prev_tag}..{tag}`" if prev_tag else f"`{tag}`"
    lines.extend(
        [
            f"*(Généré de manière 100 % déterministe depuis l'historique Git {range_lbl} — zéro intervention IA.)*",
            "",
            "---",
            "",
        ]
    )

    sec_num = 2
    if images_out:
        lines.extend(
            [
                f"## {sec_num}. Images Conteneur (Registres & Digests Immuables)",
                "",
                "| Composant | Registre | Tag | Digest immuable (`@sha256`) | Plateformes |",
                "| :--- | :--- | :--- | :--- | :--- |",
            ]
        )
        for img in images_out:
            dg = f"`{img['digest']}`" if img["digest"] else "`<pending-dry-run>`"
            plats = ", ".join(f"`{p}`" for p in img["platforms"])
            lines.append(
                f"| `{img['service']}` | {_registry_link(img)} | `{tag}` | {dg} | {plats} |"
            )
        lines.extend(["", "### Déploiement rapide (épinglé par digest)", "```bash"])
        for img in images_out:
            lines.append(f"docker pull {img['reference']}")
        lines.extend(["```", "", "---", ""])
        sec_num += 1

    if binaries_in:
        lines.extend(
            [
                f"## {sec_num}. Binaires & Installeurs Natifs",
                "",
                "| Artefact | Plateforme / Arch | Taille | SHA-256 |",
                "| :--- | :--- | ---: | :--- |",
            ]
        )
        for b in binaries_in:
            sz = _human_size(int(b.get("size_bytes", 0)))
            lines.append(
                f"| `{b.get('name', '')}` | `{b.get('platform', '')}` | `{sz}` | `{b.get('sha256', '')}` |"
            )
        lines.extend(["", "---", ""])
        sec_num += 1

    verdict_txt = (
        "`PASS — 0 Critique · 0 Élevée corrigeable`"
        if gate_pass
        else f"`FAIL — {total_crit} Critique(s) · {total_high_fix} Élevée(s) corrigeable(s)`"
    )
    lines.extend(
        [
            f"## {sec_num}. Sécurité & Supply Chain (Docker Scout · Trivy · Dépendances)",
            "",
            f"**Verdict Gate Release** : {verdict_txt}",
            "",
            "| Cible | Critique | Élevée (fixable) | Élevée (unfixed) | Moyenne | Statut |",
            "| :--- | ---: | ---: | ---: | ---: | :--- |",
        ]
    )
    for img in images_out:
        sc = img["scout"]
        lines.append(
            f"| Image `{img['service']}` | `{sc['critical']}` | `{sc['high_fixable']}` | `{sc['high_unfixed']}` | `{sc['medium']}` | `{sc['gate']}` |"
        )
    lines.append(
        f"| Dépendances code (lockfiles) | `{deps_crit}` | `{deps_high_fix}` | `{deps_high_unfix}` | `{deps_med}` | `{deps_gate}` |"
    )
    lines.extend(["", "---", ""])
    sec_num += 1

    lines.extend(
        [
            f"## {sec_num}. SBOM, Licences, Intégrité & Provenance",
            "",
            f"- **SBOM Source (CycloneDX 1.5)** : `sbom-source-{tag}.cdx.json`",
        ]
    )
    if images_out:
        lines.append(
            f"- **SBOM Images OCI (CycloneDX 1.5)** : `sbom-images-{tag}.tar.gz` *(1 `.cdx.json` par image)*"
        )
    lines.extend(
        [
            f"- **Rapports Sécurité (JSON + SARIF)** : `security-reports-{tag}.tar.gz`",
            f"- **Inventaire Licences Tierces** : `third-party-licenses-{tag}.txt`",
            f"- **Reçu Machine-Readable** : `release-manifest-{tag}.json`",
            "- **Empreintes d'intégrité** : `SHA256SUMS.txt`",
            "- **Attestation SLSA Build Provenance** : `actions/attest-build-provenance`",
            "",
            "### Vérification d'intégrité (1 commande)",
            "```bash",
            "sha256sum -c SHA256SUMS.txt",
        ]
    )
    if gh_repo:
        lines.append(f"gh attestation verify SHA256SUMS.txt -R {gh_repo}")
    lines.extend(["```", "", "---", ""])
    sec_num += 1

    lines.extend([f"## {sec_num}. Exploitation, Migrations & Airgap", ""])
    if migrations:
        lines.append(
            f"- **Migrations / Schéma détectées ({range_lbl})** : {len(migrations)} fichier(s)"
        )
        for mig in migrations[:30]:
            lines.append(f"  - {mig}")
        if len(migrations) > 30:
            lines.append(f"  - *(+{len(migrations) - 30} autres fichiers)*")
    else:
        lines.append(f"- **Migrations / Schéma détectées ({range_lbl})** : `Aucune`")
    lines.append(
        f"- **Airgap / Hors-ligne** : toutes les références sont épinglées par digest `@sha256` dans `release-manifest-{tag}.json` (0 dépendance CDN)."
    )
    if prev_tag:
        lines.append(
            f"- **Rollback** : revenir au tag `{prev_tag}` et aux digests archivés dans `release-manifest-{prev_tag}.json`."
        )
    else:
        lines.append("- **Rollback** : version initiale.")
    lines.append("")

    receipt: dict[str, Any] = {
        "schema": "ovpt.release.v1",
        "product": slug,
        "product_name": product_name,
        "repository": gh_repo,
        "tag": tag,
        "previous_tag": prev_tag,
        "commit_sha": commit_sha,
        "released_at_utc": released_at,
        "prerelease": prerelease,
        "ci_run_url": args.ci_run_url or "",
        "profiles": profiles,
        "security_gate": "PASS" if gate_pass else "FAIL",
        "images": images_out,
        "binaries": binaries_in,
        "dependencies_audit": {
            "critical": deps_crit,
            "high_fixable": deps_high_fix,
            "high_unfixed": deps_high_unfix,
            "medium": deps_med,
            "gate": deps_gate,
        },
        "migrations_changed": migrations,
        "assets": assets_out,
    }
    return "\n".join(lines), receipt


def main() -> int:
    parser = argparse.ArgumentParser(description="OVPT Canonical Zero-AI Release Renderer")
    parser.add_argument("--manifest", required=True, help="Path to .github/release-manifest.json")
    parser.add_argument("--tag", required=True, help="Release tag CalVer (e.g. v26.12.19.0)")
    parser.add_argument("--commit-sha", default="", help="Full commit SHA")
    parser.add_argument("--previous-tag", default=None, help="Optional previous tag override")
    parser.add_argument("--released-at", default="", help="Optional UTC ISO8601 timestamp")
    parser.add_argument("--prerelease", choices=["auto", "true", "false"], default="auto")
    parser.add_argument("--ci-run-url", default="", help="GitHub Actions run URL")
    parser.add_argument("--repo-dir", default=".", help="Git repository root")
    parser.add_argument("--images-digests", default="", help="JSON mapping service -> {digest, platforms}")
    parser.add_argument("--scout-summary", default="", help="JSON mapping service -> {critical, high_fixable, ...}")
    parser.add_argument("--deps-audit", default="", help="JSON {critical, high_fixable, ...}")
    parser.add_argument("--binaries", default="", help="JSON array [{name, platform, size_bytes, sha256}]")
    parser.add_argument("--assets-dir", default="", help="Directory of release assets to hash")
    parser.add_argument("--out-md", required=True, help="Output Markdown path")
    parser.add_argument("--out-json", required=True, help="Output receipt JSON path")
    parser.add_argument("--fail-on-gate", action="store_true", help="Exit 2 if security gate is FAIL")
    args = parser.parse_args()

    md, receipt = render(args)
    Path(args.out_md).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out_md).write_text(md, encoding="utf-8")
    Path(args.out_json).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out_json).write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    if args.fail_on_gate and receipt["security_gate"] != "PASS":
        print("RELEASE SECURITY GATE FAILED (Critical > 0 or High fixable > 0)", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
