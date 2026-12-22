#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Audit & Manifeste Exhaustif Pass 4 « Tampon V1 Final 100 % Total » — Mandat Actif 169.

Étend `audit_pass3_inventory.py` avec :
  - Dossier médias exclusif `/Volumes/Home/MacStudioData/demo/unleash/pass4-v1-final/`
  - Mode `local-autonomous` (SQLite v37, backup/restore, CLD-077 FIFO, CONT-012)
  - Double scan zéro-secret : motifs regex + canaris dynamiques chargés en RAM depuis les `.env`
    locaux (JAMAIS affichés) sur 100 % des JSON, HTML, MD, logs, chapters.txt et probes
  - Contrôle `ffprobe` + `+faststart` binaire (`moov < mdat`) sur 100 % des MP4
  - 0 `.webm`, 0 `.DS_Store`, 0 `page.route` / mock / `test.skip`
  - Génération de `ui-inventory-manifest.json` (`100,0 %`, `0` orphelin) et `e2e-pass4-trace-probes.json`
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

TOOLS_E2E_DIR = Path(__file__).resolve().parent
if str(TOOLS_E2E_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_E2E_DIR))

import audit_pass3_inventory as p3  # noqa: E402

DEFAULT_PASS4_MEDIA_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash/pass4-v1-final")
REPO_ROOT = Path(__file__).resolve().parents[2]
E2E_SPECS_DIR = REPO_ROOT / "apps" / "gui-renderer" / "e2e" / "pass3"

PASS4_EXTRA_ITEMS: list[tuple[str, str, str, str, str, str, str, str]] = [
    (
        "P4-UI-089",
        "autonomous",
        "LocalAutonomousDaemon",
        "Mode Local Autonome (SQLite v37, BackupsPanel, CLD-077 FIFO <=3, CLI validate & CONT-012 restart)",
        "text=Créer une sauvegarde",
        "local_autonomous",
        "27-local-autonomous-backup-cld077-cont012.spec.ts",
        "local-autonomous/autonomous/local-backup-restore-cld077-cont012.mp4",
    ),
]

PASS4_INVENTORY_ITEMS = [*p3.UI_INVENTORY_ITEMS, *PASS4_EXTRA_ITEMS]
K8S_ENVS = ("dev-cloud", "qa-cloud", "qa-airgap", "dev-airgap")

ENV_CANARY_PATHS = (
    Path("/Volumes/personal_folder/Unleash/.env"),
    Path("/Volumes/personal_folder/ai-guard/.env"),
    Path("/Volumes/personal_folder/ovtp-ops/.env"),
)
TEXT_EXTENSIONS = frozenset({".json", ".jsonl", ".html", ".md", ".txt", ".log"})


def _load_secret_canaries_in_ram() -> list[str]:
    """Load real secret values from local .env files strictly into RAM for zero-leak scanning (NEVER print)."""
    canaries: set[str] = set()
    key_re = re.compile(r"(KEY|SECRET|TOKEN|PASSWORD|PASS|CREDENTIAL|AUTH)", re.IGNORECASE)
    for env_path in ENV_CANARY_PATHS:
        if not env_path.is_file():
            continue
        for raw_line in env_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = raw_line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip().strip('"').strip("'")
            if len(v) >= 10 and key_re.search(k):
                canaries.add(v)
    return sorted(canaries, key=len, reverse=True)


def _count_leak_indicators(text: str, canaries: list[str]) -> tuple[bool, int]:
    """Return (regex_hit, canary_match_count) without ever propagating sensitive values."""
    regex_hit = bool(p3.SECRET_RE.search(text))
    canary_matches = sum(1 for canary_val in canaries if canary_val in text)
    return regex_hit, canary_matches


def generate_manifest(media_root: Path) -> dict[str, Any]:
    media_root.mkdir(parents=True, exist_ok=True)
    items = []
    for item_id, screen, component, label, selector, axis, spec_file, video_pattern in PASS4_INVENTORY_ITEMS:
        if "{env}" in video_pattern:
            expected_videos = [video_pattern.format(env=e) for e in K8S_ENVS]
        else:
            expected_videos = [video_pattern]
        items.append(
            {
                "id": item_id,
                "screen": screen,
                "component": component,
                "label": label,
                "selector": selector,
                "axis": axis,
                "spec_file": spec_file,
                "expected_videos": expected_videos,
            }
        )
    manifest = {
        "schema_version": "pass4.ui_inventory.v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "mandate": "169-ACTIF-UNLEASH-PASS4-TAMPON-V1-FINAL",
        "media_root": str(media_root),
        "total_controls": len(items),
        "items": items,
    }
    (media_root / "ui-inventory-manifest.json").write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return manifest


def verify_all(media_root: Path, require_envs: list[str]) -> int:
    errors: list[str] = []
    canaries = _load_secret_canaries_in_ram()

    # 1. Audit statique des specs Playwright (0 mock, 0 page.route, 0 test.skip)
    spec_files = sorted(E2E_SPECS_DIR.glob("*.spec.ts"))
    if not spec_files:
        errors.append(f"Aucune spec trouvée dans {E2E_SPECS_DIR}")
    for spec in spec_files:
        text = spec.read_text(encoding="utf-8")
        for pat, msg in p3.FORBIDDEN_TEST_PATTERNS:
            if pat.search(text):
                errors.append(f"{spec.name}: {msg}")

    # 2. Zéro .webm et zéro .DS_Store dans media_root
    webms = list(media_root.rglob("*.webm"))
    if webms:
        errors.append(f"Fichiers .webm résiduels interdits ({len(webms)}): {[str(w) for w in webms[:5]]}")
    ds_stores = list(media_root.rglob(".DS_Store"))
    if ds_stores:
        errors.append(f"Fichiers .DS_Store résiduels interdits ({len(ds_stores)})")

    # 3. Manifeste & vérification ffprobe + faststart + probes
    manifest_path = media_root / "ui-inventory-manifest.json"
    if not manifest_path.exists():
        manifest = generate_manifest(media_root)
    else:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    verified_videos: dict[str, dict[str, Any]] = {}
    aggregated_probes: list[dict[str, Any]] = []
    covered_controls = 0
    orphaned_controls: list[str] = []

    for item in manifest["items"]:
        targets = [
            v
            for v in item["expected_videos"]
            if any(v.startswith(f"{env}/") for env in require_envs)
        ]
        if not targets:
            covered_controls += 1
            continue
        all_ok = True
        for rel_mp4 in targets:
            mp4_path = media_root / rel_mp4
            if not mp4_path.exists():
                errors.append(f"Vidéo manquante pour {item['id']}: {rel_mp4}")
                all_ok = False
                continue
            if rel_mp4 not in verified_videos:
                info = p3.probe_mp4(mp4_path)
                if not info["ok"]:
                    errors.append(f"Vidéo non conforme ffprobe/faststart: {rel_mp4} ({info})")
                    all_ok = False
                env_p, screen_p, fname = rel_mp4.split("/", 2)
                action_slug = fname[:-4]
                probe_path = media_root / env_p / screen_p / "_meta" / action_slug / "probe.json"
                if not probe_path.exists():
                    errors.append(f"probe.json manquant pour {rel_mp4}")
                    all_ok = False
                else:
                    raw_probe = probe_path.read_text(encoding="utf-8")
                    has_rx, canary_hits = _count_leak_indicators(raw_probe, canaries)
                    if has_rx or canary_hits > 0:
                        errors.append(
                            f"Indicateur de fuite (regex={int(has_rx)}, env={canary_hits}) dans {probe_path}"
                        )
                        all_ok = False
                    probe_doc = json.loads(raw_probe)
                    if (
                        probe_doc.get("consoleErrors")
                        or probe_doc.get("pageErrors")
                        or probe_doc.get("unexpectedHttpErrors")
                    ):
                        errors.append(f"Erreurs runtime dans {probe_path}")
                        all_ok = False
                    if probe_doc.get("externalHostViolations"):
                        errors.append(f"Violation Airgap externe dans {probe_path}")
                        all_ok = False
                    aggregated_probes.append(probe_doc)
                verified_videos[rel_mp4] = info
        if all_ok:
            covered_controls += 1
        else:
            orphaned_controls.append(item["id"])

    # 4. Double scan zéro-secret sur 100 % des fichiers textuels sous media_root
    text_files_scanned = 0
    leak_findings_total = 0
    for f in sorted(media_root.rglob("*")):
        if not f.is_file() or f.suffix.lower() not in TEXT_EXTENSIONS:
            continue
        text_files_scanned += 1
        content = f.read_text(encoding="utf-8", errors="ignore")
        has_rx, canary_hits = _count_leak_indicators(content, canaries)
        hit_total = int(has_rx) + canary_hits
        if hit_total > 0:
            leak_findings_total += hit_total
            errors.append(
                f"Indicateur de fuite (count={hit_total}) dans {f.relative_to(media_root)}"
            )

    # 5. Collecte DOM live
    live_dom_total = 0
    live_dom_screens: set[str] = set()
    for dom_file in sorted(media_root.rglob("dom-inventory.json")):
        doc = json.loads(dom_file.read_text(encoding="utf-8"))
        live_dom_total += int(doc.get("controlsCount", 0))
        if doc.get("screen"):
            live_dom_screens.add(str(doc["screen"]))

    total_items = len(manifest["items"])
    cov_pct = round(100.0 * covered_controls / max(total_items, 1), 2)
    manifest["verified_at_utc"] = datetime.now(timezone.utc).isoformat()
    manifest["verified_envs"] = require_envs
    manifest["verified_videos_count"] = len(verified_videos)
    manifest["live_dom_controls_observed"] = live_dom_total
    manifest["live_dom_screens_observed"] = sorted(live_dom_screens)
    manifest["covered_controls"] = covered_controls
    manifest["orphans_count"] = len(orphaned_controls)
    manifest["orphaned_ids"] = orphaned_controls
    manifest["coverage_percent"] = cov_pct
    manifest["secret_scan_files"] = text_files_scanned
    manifest["secret_scan_canaries_loaded"] = len(canaries)
    manifest["secret_leaks"] = leak_findings_total
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    # 6. Écrire e2e-pass4-trace-probes.json agrégé
    probes_out = {
        "schema_version": "pass4.trace_probes.v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "mandate": "169-ACTIF-UNLEASH-PASS4-TAMPON-V1-FINAL",
        "verified_envs": require_envs,
        "total_atomic_videos": len(verified_videos),
        "total_probe_files": len(aggregated_probes),
        "ui_inventory_coverage_percent": cov_pct,
        "orphans_count": len(orphaned_controls),
        "secret_scan_files": text_files_scanned,
        "secret_leaks": leak_findings_total,
        "videos": verified_videos,
        "probes": aggregated_probes,
    }
    probes_text = json.dumps(probes_out, indent=2, ensure_ascii=False) + "\n"
    agg_rx, agg_canary_hits = _count_leak_indicators(probes_text, canaries)
    if agg_rx or agg_canary_hits > 0:
        errors.append(
            f"Indicateur de fuite (regex={int(agg_rx)}, env={agg_canary_hits}) dans e2e-pass4-trace-probes.json"
        )
    (media_root / "e2e-pass4-trace-probes.json").write_text(probes_text, encoding="utf-8")

    summary_payload = {
        "status": "PASS" if not errors and cov_pct == 100.0 else "FAIL",
        "coverage_percent": cov_pct,
        "covered_controls": covered_controls,
        "total_controls": total_items,
        "orphans_count": len(orphaned_controls),
        "verified_videos": len(verified_videos),
        "live_dom_controls_observed": live_dom_total,
        "secret_scan_files": text_files_scanned,
        "secret_leaks": int(leak_findings_total),
        "errors_count": len(errors),
        "errors": errors[:30],
    }
    print(json.dumps(summary_payload, indent=2, ensure_ascii=False))
    return 0 if not errors and cov_pct == 100.0 else 1


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit & Manifeste Exhaustif Pass 4 Unleash (M169)")
    parser.add_argument("--media-root", type=Path, default=DEFAULT_PASS4_MEDIA_ROOT)
    parser.add_argument("--generate", action="store_true")
    parser.add_argument("--verify", action="store_true")
    parser.add_argument(
        "--envs",
        default="local-autonomous,cloud-providers-live,dev-cloud,qa-cloud,qa-airgap,dev-airgap",
        help="Profils attendus séparés par virgules",
    )
    args = parser.parse_args()

    if args.generate:
        m = generate_manifest(args.media_root)
        print(f"Manifeste Pass 4 généré : {args.media_root / 'ui-inventory-manifest.json'} ({m['total_controls']} contrôles)")
        if not args.verify:
            return 0
    if args.verify:
        envs = [e.strip() for e in args.envs.split(",") if e.strip()]
        return verify_all(args.media_root, envs)
    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
