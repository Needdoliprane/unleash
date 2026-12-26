#!/usr/bin/env python3
"""OVPT Canonical Zero-AI Release Renderer (ovpt.release.v1 · v1.9 CalVer vYY.MM.DD.FIX).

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
from fnmatch import fnmatchcase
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
    if args[0] == "log":
        # Release files are UTF-8 even when Git is configured for a local terminal.
        args = ["log", "--encoding=UTF-8", *args[1:]]
    if "-z" in args:
        proc = subprocess.run(
            ["git", *args],
            cwd=str(cwd),
            capture_output=True,
            text=False,
            check=False,
        )
        if proc.returncode != 0:
            err = proc.stderr.decode("utf-8", "replace") if isinstance(proc.stderr, bytes) else proc.stderr
            raise SystemExit(f"git {args[0]} failed ({proc.returncode}): {err.strip()}")
        # Delimited paths/records retain their whitespace and original line endings.
        return proc.stdout.decode("utf-8", "surrogateescape") if isinstance(proc.stdout, bytes) else proc.stdout
    proc = subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(f"git {args[0]} failed ({proc.returncode}): {proc.stderr.strip()}")
    return proc.stdout.strip()


def _valid_calver(tag: str) -> bool:
    if not VALID_RELEASE_TAG_RE.fullmatch(tag) or ".." in tag or tag.endswith((".", ".lock")):
        return False
    yy, mm, dd, _ = tag[1:].split(".", 3)
    try:
        date(2000 + int(yy), int(mm), int(dd))
    except ValueError:
        return False
    return True


def _is_known_previous_tag(cand: str) -> bool:
    return _valid_calver(cand) or bool(LEGACY_SEMVER_TAG_RE.fullmatch(cand))


def _key(value: str) -> tuple[tuple[int, ...], bool, tuple[tuple[int, int | str], ...]]:
    core, _, suffix = value[1:].partition("-")
    # Compare every prerelease component, including beta.2 versus beta.10.
    # A stable release follows all prereleases with the same numeric core.
    identifiers = tuple((0, int(x)) if x.isdecimal() else (1, x) for x in suffix.split("."))
    return tuple(map(int, core.split("."))), not suffix, identifiers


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
    legacy = (s for s in candidates if LEGACY_SEMVER_TAG_RE.fullmatch(s))
    return max(legacy, key=_key, default="")


def _breaking_trailer(body: str) -> bool:
    fence = ""
    for line in body.splitlines():
        marker = re.match(r"^ {0,3}(`{3,}|~{3,})(.*)$", line)
        if fence:
            if marker and marker[1].startswith(fence) and not marker[2].strip():
                fence = ""
            continue
        if marker:
            fence = marker[1]
        elif re.match(r"^BREAKING[ -]CHANGE:[ \t]+\S", line):
            return True
    return False


def _list_label(text: str) -> str:
    # Preserve leading punctuation that Markdown would turn into a nested block.
    if re.match(r"(?:#{1,6}(?:\s|$)|>|[-+*](?:\s|$)|\[[ xX]\](?:\s|$))", text):
        return "\\" + text
    return re.sub(r"^([0-9]{1,9})([.)])(?=\s|$)", r"\1\\\2", text)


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
            "-z",
            "--format=%H%x00%s%x00%b",
            rev_range,
        ],
        repo_dir,
    )
    if not raw:
        return buckets

    # Git -z uses NUL between records. Subjects and bodies can contain US and RS.
    fields = raw.removesuffix("\0").split("\0")
    if len(fields) % 3:
        raise SystemExit("Historique Git incomplet")
    for pos in range(0, len(fields), 3):
        parts = fields[pos:pos + 3]
        full_sha = parts[0].strip()
        subject = (parts[1].strip() if len(parts) > 1 else "") or "Commit sans objet"
        body = parts[2].strip() if len(parts) > 2 else ""
        short_sha = full_sha[:8]
        m = CONVENTIONAL_RE.match(subject)
        is_breaking = _breaking_trailer(body) or (m is not None and bool(m.group("bang")))
        if m:
            ctype = m.group("type").lower()
            scope = m.group("scope")
            desc = m.group("desc").strip()
            prefix = f"**{scope}** : " if scope else ""
            entry = f"- {prefix}{desc if prefix else _list_label(desc)} (`{short_sha}`)"
            if is_breaking:
                buckets["breaking"].append(entry)
            security_scope = re.search(
                r"(?<![a-z0-9])(?:sec|security|secure|secrets?|secnumcloud|secops|appsec|infosec|devsecops)(?![a-z0-9])",
                scope or "", re.IGNORECASE,
            )
            if ctype in ("sec", "security") or security_scope or "CVE-" in subject or "CLD-" in subject:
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
            entry = f"- {_list_label(subject)} (`{short_sha}`)"
            if is_breaking:
                buckets["breaking"].append(entry)
            if "CVE-" in subject or "CLD-" in subject:
                buckets["security"].append(entry)
            else:
                buckets["other"].append(entry)
    return buckets


def _matches_migration(name: str, pattern: str) -> bool:
    # Git paths are relative to the repository root. Path.match treats **
    # like a single component and full_match is unavailable before Python 3.13.
    names = name.split("/")
    parts = pattern.removeprefix("./").split("/")

    # Prefix lengths matching the pattern so far. A recursive component can
    # consume any remaining number of components, including zero.
    positions = {0}
    for part in parts:
        if not positions:
            return False
        if part == "**":
            positions = set(range(min(positions), len(names) + 1))
        else:
            positions = {i + 1 for i in positions if i < len(names) and fnmatchcase(names[i], part)}
    return len(names) in positions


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
        if any(_matches_migration(name, pattern) for pattern in globs):
            changed.append(f"{status} `{name}`" if status else f"`{name}`")
    return sorted(set(changed))


def _load_json(path: str | None, default: Any, *, required_if_named: bool = False) -> Any:
    if not path:
        return default
    p = Path(path)
    if not p.is_file():
        if required_if_named:
            raise SystemExit(f"Inventaire absent : {path}")
        return default
    return json.loads(p.read_text(encoding="utf-8-sig"))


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
    if registry == "ghcr" and repo.lower().startswith("ghcr.io/"):
        repo = repo.split("/", 1)[1]
    url = "" if img.get("url") is None else str(img["url"]).strip()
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

    images = manifest_cfg.get("images", [])
    if not isinstance(images, list) or not all(
        isinstance(item, dict) and isinstance(item.get("service"), str) and item["service"].strip()
        for item in images
    ):
        raise SystemExit("Inventaire d’images invalide : un nom de service est requis par image.")

    tag = args.tag.strip()
    if not _valid_calver(tag):
        raise SystemExit(
            f"Tag CalVer invalide (attendu vYY.MM.DD.FIX, ex. v26.12.19.0) : {tag!r}"
        )

    # Full object names can still refer to annotated tags. Always peel them.
    revision = args.commit_sha or "HEAD"
    commit_sha = _run_git(["rev-parse", "--verify", f"{revision}^{{commit}}"], repo_dir)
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
    if args.released_at:
        value = args.released_at
        try:
            # The ISO parser can normalize an overflowing minute or second in an offset.
            offset = re.search(r"[+-]\d{2}:?(\d{2})(?::?(\d{2})(?:[.,]\d+)?)?$", value)
            if offset and any(int(part) >= 60 for part in offset.groups() if part):
                raise ValueError("décalage UTC invalide")
            stamp = datetime.fromisoformat(value.removesuffix("Z") + ("+00:00" if value.endswith("Z") else ""))
            if stamp.tzinfo is None:
                raise ValueError("fuseau horaire manquant")
            utc = stamp.astimezone(timezone.utc)
            # An integral offset preserves the original fraction, including
            # digits beyond microseconds, even when seconds are explicit.
            fraction = re.search(
                r"\d\d:?\d\d:?\d\d[.,]([0-9]{7,})(?:Z|[+-]\d\d(?::?\d\d(?::?\d\d(?:[.,]0+)?)?)?)$",
                value,
            )
            if fraction:
                released_at = utc.isoformat(timespec="seconds").removesuffix("+00:00") + "." + fraction[1] + "Z"
            else:
                released_at = utc.isoformat().replace("+00:00", "Z")
        except (ValueError, OverflowError) as exc:
            raise SystemExit(f"Horodatage de livraison invalide : {value!r}") from exc
    else:
        released_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    prerelease = args.prerelease == "true" or (args.prerelease == "auto" and "-" in tag)

    product_name = str(manifest_cfg.get("product_name", manifest_cfg.get("slug", "OVPT")))
    slug = str(manifest_cfg.get("slug", product_name.lower()))
    gh_repo = str(manifest_cfg.get("github_repository", "")).strip()

    def string_list(value: Any, label: str) -> list[str]:
        if isinstance(value, str) and value.strip():
            return [value]
        if isinstance(value, list) and all(isinstance(s, str) and s.strip() for s in value):
            return value
        raise SystemExit(f"Valeurs de livraison invalides : {label}")

    profiles = string_list(manifest_cfg.get("profiles", []), "profiles")
    migrations_globs = string_list(manifest_cfg.get("migrations_globs", []), "migrations_globs")

    digests_in = _load_json(args.images_digests, {}, required_if_named=True)
    scout_in = _load_json(args.scout_summary, {})
    deps_in = _load_json(args.deps_audit, {})
    binaries_in = _load_json(args.binaries, [], required_if_named=True)
    if not isinstance(binaries_in, list) or not all(isinstance(item, dict) for item in binaries_in):
        raise SystemExit("Inventaire de binaires invalide : tableau JSON d’objets attendu.")
    for binary in binaries_in:
        size = binary.get("size_bytes")
        if size is None or (type(size) is int and size >= 0):
            continue
        if isinstance(size, str) and re.fullmatch(r"[0-9]+", size.strip()):
            continue
        raise SystemExit("Taille de binaire invalide : nombre entier positif ou nul attendu.")

    # Merge configured images with observed digests & scout results
    images_out: list[dict[str, Any]] = []
    for cfg_img in images:
        svc = str(cfg_img["service"])
        obs = digests_in.get(svc, {}) if isinstance(digests_in, dict) else {}
        scout = scout_in.get(svc, {}) if isinstance(scout_in, dict) else {}
        crit = int(scout.get("critical", 0))
        high_fix = int(scout.get("high_fixable", 0))
        high_unfix = int(scout.get("high_unfixed", 0))
        med = int(scout.get("medium", 0))
        gate = str(scout.get("gate") or ("PASS" if crit == 0 and high_fix == 0 else "FAIL"))
        digest = str(obs.get("digest", cfg_img.get("digest", "")) or "").strip()
        platforms = string_list(
            obs.get("platforms") or cfg_img.get("platforms") or ["linux/amd64"], "platforms"
        )
        registry = str(cfg_img.get("registry", "dockerhub")).lower()
        repo = str(cfg_img.get("repository", "")).strip()
        if registry == "ghcr" and repo.lower().startswith("ghcr.io/"):
            repo = repo.split("/", 1)[1]
        url = "" if cfg_img.get("url") is None else str(cfg_img["url"]).strip()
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
    if args.assets_dir:
        if not Path(args.assets_dir).is_dir():
            raise SystemExit(f"Répertoire d'artefacts absent : {args.assets_dir}")
        # A previous render may be co-located with the inputs. Its notes and
        # receipt are about to be replaced, so neither is a release asset.
        outputs = [Path(p) for p in (args.out_md, args.out_json) if p]
        for binary in binaries_in:
            name = binary.get("name")
            if not name or not isinstance(name, str) or Path(name).name != name:
                continue
            artifact = Path(args.assets_dir) / name
            if any(
                artifact.resolve() == dest.resolve()
                or (artifact.is_file() and dest.exists() and artifact.samefile(dest))
                for dest in outputs
            ):
                raise SystemExit(f"Sortie confondue avec un binaire déclaré : {name}")
        for entry in sorted(Path(args.assets_dir).iterdir(), key=lambda p: p.name):
            if entry.is_file() and not any(p.exists() and p.samefile(entry) for p in outputs):
                before = entry.stat()
                digest = _sha256_file(entry)
                after = entry.stat()
                keys = ("st_dev", "st_ino", "st_size", "st_mtime_ns", "st_ctime_ns")
                if any(getattr(before, field) != getattr(after, field) for field in keys):
                    raise SystemExit(f"Artefact modifié pendant le relevé : {entry.name}")
                assets_out.append(
                    {
                        "name": entry.name,
                        "sha256": digest,
                        "size_bytes": after.st_size,
                    }
                )

    # The same installer cannot have two measured sizes, even without local assets.
    declared_sizes: dict[tuple[str, str], str] = {}
    for entry in binaries_in:
        if not entry.get("name") or entry.get("size_bytes") is None:
            continue
        key = (str(entry["name"]), str(entry.get("platform", "")))
        amount = str(entry["size_bytes"]).strip().lstrip("0") or "0"
        if declared_sizes.setdefault(key, amount) != amount:
            raise SystemExit(f"Tailles incompatibles pour le même installateur : {key[0]}")

    # A local asset and a listed installer bearing the same name describe one file.
    by_name = {asset["name"]: asset for asset in assets_out}
    for binary in binaries_in:
        name = binary.get("name")
        asset = by_name.get(name)
        if asset is None and args.assets_dir and isinstance(name, str) and Path(name).name == name:
            # The filesystem may consider two Unicode spellings the same file.
            file = Path(args.assets_dir) / name
            if file.is_file():
                asset = next((a for a in assets_out if file.samefile(file.with_name(a["name"]))), None)
        if asset is None:
            continue
        if binary.get("size_bytes") is None:
            binary["size_bytes"] = asset["size_bytes"]
        measured = str(binary["size_bytes"]).strip().lstrip("0") or "0"
        if measured != str(asset["size_bytes"]) or (
            "sha256" in binary and str(binary["sha256"]).lower() != asset["sha256"]
        ):
            raise SystemExit(f"Binaire différent du fichier joint : {asset['name']}")
        binary.setdefault("sha256", asset["sha256"])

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

    # Resolve the previous label once for the log, migration diff and count.
    base_sha = ""
    if prev_tag:
        base_sha = _run_git(
            ["log", "--no-walk", "--format=%H", f"refs/tags/{prev_tag}^{{commit}}", "--"],
            repo_dir,
        )
        if not re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", base_sha):
            raise SystemExit("Révision de départ introuvable")
    commits = _collect_commits(base_sha, commit_sha, repo_dir)
    migrations = _detect_migrations(base_sha, commit_sha, migrations_globs, repo_dir)

    revision_range = f"{base_sha}..{commit_sha}" if base_sha else commit_sha
    history_count = int(_run_git(["rev-list", "--no-merges", "--count", revision_range], repo_dir))
    canal = "Pre-release" if prerelease else "Stable"
    diff_link = (
        f"[diff `{prev_tag}...{tag}`](https://github.com/{gh_repo}/compare/{prev_tag}...{tag})"
        if (prev_tag and gh_repo)
        else f"diff `{prev_tag}...{tag}`" if prev_tag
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

    if _run_git(["rev-parse", "--is-shallow-repository"], repo_dir) == "true":
        boundary_path = _run_git(["rev-parse", "--git-path", "shallow"], repo_dir)
        boundaries = (repo_dir / boundary_path).read_text(encoding="ascii").splitlines()
        roots = _run_git(["rev-list", "--max-parents=0", revision_range], repo_dir).splitlines()
        if set(roots).intersection(boundaries):
            lines.extend([
                "> Historique partiel : la plage atteint la limite de profondeur du dépôt. "
                "Des changements ou des versions antérieures peuvent manquer.",
                "",
            ])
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
        # The detail view excludes merges. An empty view alone cannot establish
        # that the version is a re-tag of the same tree.
        if int(_run_git(["rev-list", "--count", "--max-count=1", revision_range], repo_dir)):
            lines.extend(["- Aucun détail hors fusions. Consulter les changements de la plage Git.", ""])
        else:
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

    pending_images = sum(not image["digest"] for image in images_out)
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
        label = "références provisoires" if pending_images else "épinglé par digest"
        lines.extend(["", f"### Déploiement rapide ({label})", "```bash"])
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
            sz = _human_size(int(b["size_bytes"])) if b.get("size_bytes") is not None else "Non mesurée"
            name = str(b.get("name", "")).replace("|", r"\|")
            platform = str(b.get("platform", "")).replace("|", r"\|")
            lines.append(
                f"| `{name}` | `{platform}` | `{sz}` | `{b.get('sha256', '')}` |"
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
            prefix, _, code = mig.partition("`")
            name = code.removesuffix("`")
            if "`" in name:
                # A delimiter longer than any run in the path keeps the filename literal.
                fence = "`" * (1 + max(map(len, re.findall(r"`+", name))))
                mig = f"{prefix}{fence} {name} {fence}"
            lines.append(f"  - {mig}")
        if len(migrations) > 30:
            lines.append(f"  - *(+{len(migrations) - 30} autres fichiers)*")
    else:
        lines.append(f"- **Migrations / Schéma détectées ({range_lbl})** : `Aucune`")
    if not images_out:
        lines.append("- **Airgap / Hors-ligne** : aucune image déclarée.")
    elif pending_images:
        lines.append(f"- **Airgap / Hors-ligne** : {pending_images} référence(s) d'image en attente.")
    else:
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

    # Reject conflicting destinations before writing either half of the release.
    paths = [Path(p).resolve() for p in (args.manifest, args.images_digests, args.binaries,
                                        args.scout_summary, args.deps_audit) if p]
    for output in (args.out_md, args.out_json):
        dest = Path(output).resolve()
        if any(dest == p or (dest.exists() and p.exists() and dest.samefile(p)) for p in paths):
            parser.error(f"Sortie confondue avec un fichier source ou l'autre sortie : {output}")
        paths.append(dest)

    md, receipt = render(args)
    # Stage both results before exposing either one. Roll back the first
    # replacement when the second raises a recoverable filesystem error.
    import shutil
    import tempfile
    from contextlib import ExitStack

    outputs = [Path(p).resolve() for p in (args.out_md, args.out_json)]
    bodies = [md, json.dumps(receipt, indent=2, ensure_ascii=False) + "\n"]
    with ExitStack() as cleanup:
        staged = []
        for dest, body in zip(outputs, bodies):
            dest.parent.mkdir(parents=True, exist_ok=True)
            if dest.exists() and not dest.is_file():
                raise SystemExit(f"Destination de livraison non régulière : {dest}")
            folder = cleanup.enter_context(tempfile.TemporaryDirectory(dir=dest.parent))
            stage = Path(folder) / "new"
            stage.write_text(body, encoding="utf-8")
            if dest.is_file():
                shutil.copymode(dest, stage)
            staged.append(stage)
        backup = staged[0].with_name("previous")
        if outputs[0].exists():
            shutil.copy2(outputs[0], backup)
        os.replace(staged[0], outputs[0])
        try:
            os.replace(staged[1], outputs[1])
        except OSError:
            if backup.exists():
                os.replace(backup, outputs[0])
            else:
                outputs[0].unlink()
            raise

    if args.fail_on_gate and receipt["security_gate"] != "PASS":
        print("RELEASE SECURITY GATE FAILED (Critical > 0 or High fixable > 0)", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
