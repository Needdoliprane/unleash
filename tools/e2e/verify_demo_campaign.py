#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Vérificateur QA automatique de la campagne vidéo 1080p OVPT Unleash (Mandat Actif 74).

Contrôle sur 100 % des dossiers sous `/Volumes/Home/MacStudioData/demo/unleash/` :
- `ffprobe` sur chaque `demo.mp4` : `width=1920`, `height=1080`, `codec_name=h264`,
  `pix_fmt=yuv420p`, `avg_frame_rate~30`, `duration > 10.0s`, atome `moov` avant `mdat` (`+faststart`).
- Kit complet : `demo.mp4`, `thumbnail.png`, `chapters.txt`, `youtube-description.md`,
  `backend-probes.json` (`oracle2_pass=true`), `summary.md` (contenant SHA Git exact, date,
  statut PASS et commande de rejeu 1-ligne), `steps/*.png` (>= 2 captures).
- Hygiène stricte : 0 `.webm` résiduel, 0 `.DS_Store`, 0 dossier horodaté parasite,
  fraîcheur SHA uniforme si `--expected-sha` est fourni, et 0 fuite de secret regex (`INV-052`).
- Présence des 8 fichiers maîtres obligatoires à la racine (`INDEX.md`, `gaps-audit.md`,
  `functional-matrix.md`, `functional-matrix.json`, `buttons-coverage.md`,
  `deployments-matrix.md`, `resilience-report.md`, `ux-friction-log.md`, `visual-ux-audit.md`).
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import subprocess
import sys
from pathlib import Path
from typing import Any

DEFAULT_DEMO_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash")
REQUIRED_ROOT_FILES = (
    "INDEX.md",
    "SHOWCASE.html",
    "providers-backends-matrix.md",
    "gaps-audit.md",
    "audit-closure-matrix.md",
    "functional-matrix.md",
    "functional-matrix.json",
    "buttons-coverage.md",
    "deployments-matrix.md",
    "resilience-report.md",
    "ux-friction-log.md",
    "visual-ux-audit.md",
)
SECRET_REGEXES = (
    re.compile(r"\bsk-[0-9A-Za-z_-]{18,}\b"),
    re.compile(r"\bsk-ant-[0-9A-Za-z_-]{16,}\b"),
    re.compile(r"\bAIza[0-9A-Za-z_-]{20,}\b"),
    re.compile(r"\bghp_[0-9A-Za-z]{20,}\b"),
    re.compile(r"\beyJ[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\.[0-9A-Za-z_-]{12,}\b"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
)
TIMESTAMP_DIR_RE = re.compile(r".*-202\d-\d{2}-\d{2}T.*Z$")


def has_faststart_moov_before_mdat(mp4_path: Path) -> bool:
    """Vérifie au niveau des atomes MP4 que `moov` précède `mdat` (+faststart)."""
    with mp4_path.open("rb") as fh:
        pos = 0
        file_size = mp4_path.stat().st_size
        moov_pos: int | None = None
        mdat_pos: int | None = None
        while pos + 8 <= file_size:
            fh.seek(pos)
            header = fh.read(8)
            if len(header) < 8:
                break
            size, box_type = struct.unpack(">I4s", header)
            if size == 1:
                ext = fh.read(8)
                if len(ext) < 8:
                    break
                size = struct.unpack(">Q", ext)[0]
            elif size == 0:
                size = file_size - pos
            if box_type == b"moov" and moov_pos is None:
                moov_pos = pos
            elif box_type == b"mdat" and mdat_pos is None:
                mdat_pos = pos
            if moov_pos is not None and mdat_pos is not None:
                break
            if size < 8:
                break
            pos += size
    return moov_pos is not None and (mdat_pos is None or moov_pos < mdat_pos)


def ffprobe_video(mp4_path: Path) -> dict[str, Any]:
    proc = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,width,height,codec_name,profile,pix_fmt,avg_frame_rate,sample_rate:format=duration",
            "-of",
            "json",
            str(mp4_path),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"ffprobe erreur sur {mp4_path}: {proc.stderr.strip()}")
    data = json.loads(proc.stdout)
    streams = data.get("streams") or []
    v_stream = next((s for s in streams if s.get("codec_type") == "video"), None) or (streams[0] if streams else {})
    a_stream = next((s for s in streams if s.get("codec_type") == "audio"), None) or {}
    fmt = data.get("format") or {}
    fps_raw = str(v_stream.get("avg_frame_rate") or "0/1")
    num, _, den = fps_raw.partition("/")
    fps = (float(num) / float(den)) if den and float(den) > 0 else float(num or 0)
    return {
        "width": int(v_stream.get("width") or 0),
        "height": int(v_stream.get("height") or 0),
        "codec_name": str(v_stream.get("codec_name") or ""),
        "profile": str(v_stream.get("profile") or ""),
        "pix_fmt": str(v_stream.get("pix_fmt") or ""),
        "fps": round(fps, 2),
        "audio_codec": str(a_stream.get("codec_name") or ""),
        "audio_sample_rate": int(a_stream.get("sample_rate") or 0),
        "duration": round(float(fmt.get("duration") or 0.0), 2),
        "faststart": has_faststart_moov_before_mdat(mp4_path),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Contrôle qualité automatique campagne vidéo 1080p M86")
    parser.add_argument("--root", type=Path, default=DEFAULT_DEMO_ROOT)
    parser.add_argument("--expected-sha", default="", help="SHA Git court attendu dans chaque summary.md")
    parser.add_argument("--expected-count", type=int, default=56, help="Nombre minimal de dossiers vidéo attendus")
    args = parser.parse_args()

    root: Path = args.root
    errors: list[str] = []

    if not root.is_dir():
        print(f"[FAIL] Dossier absent : {root}", file=sys.stderr)
        return 1

    # 1. Fichiers maîtres à la racine
    for req in REQUIRED_ROOT_FILES:
        if not (root / req).is_file():
            errors.append(f"Fichier maître manquant à la racine : {req}")

    # 2. Hygiène : 0 .DS_Store, 0 .webm, 0 dossier horodaté parasite
    for ds in root.rglob(".DS_Store"):
        errors.append(f"Fichier parasite .DS_Store trouvé : {ds}")
    for wb in root.rglob("*.webm"):
        errors.append(f"Fichier .webm résiduel trouvé : {wb}")

    demo_dirs = sorted(p for p in root.iterdir() if p.is_dir())
    if len(demo_dirs) < args.expected_count:
        errors.append(f"Nombre de dossiers vidéo insuffisant : {len(demo_dirs)} < {args.expected_count}")

    total_duration = 0.0
    for d in demo_dirs:
        if TIMESTAMP_DIR_RE.match(d.name):
            errors.append(f"Dossier horodaté parasite détecté : {d.name}")
            continue
        mp4 = d / "demo.mp4"
        for req_file in ("demo.mp4", "thumbnail.png", "chapters.txt", "youtube-description.md", "backend-probes.json", "summary.md"):
            if not (d / req_file).is_file():
                errors.append(f"{d.name}: fichier manquant `{req_file}`")
        steps = sorted((d / "steps").glob("*.png")) if (d / "steps").is_dir() else []
        if len(steps) < 2:
            errors.append(f"{d.name}: captures insuffisantes dans steps/ ({len(steps)})")
        if mp4.is_file():
            try:
                info = ffprobe_video(mp4)
                total_duration += info["duration"]
                if info["width"] != 1920 or info["height"] != 1080:
                    errors.append(f"{d.name}: résolution non 1080p ({info['width']}x{info['height']})")
                if info["codec_name"] != "h264":
                    errors.append(f"{d.name}: codec != h264 ({info['codec_name']})")
                if info["profile"] != "High":
                    errors.append(f"{d.name}: profile != High ({info['profile']})")
                if info["pix_fmt"] != "yuv420p":
                    errors.append(f"{d.name}: pix_fmt != yuv420p ({info['pix_fmt']})")
                if not (29.0 <= info["fps"] <= 31.0):
                    errors.append(f"{d.name}: fps hors 30fps ({info['fps']})")
                if info["audio_codec"] != "aac":
                    errors.append(f"{d.name}: audio_codec != aac ({info['audio_codec']})")
                if info["audio_sample_rate"] != 48000:
                    errors.append(f"{d.name}: audio_sample_rate != 48000 ({info['audio_sample_rate']})")
                if info["duration"] <= 10.0:
                    errors.append(f"{d.name}: durée <= 10s ({info['duration']}s)")
                if not info["faststart"]:
                    errors.append(f"{d.name}: +faststart absent (moov après mdat)")
            except Exception as exc:
                errors.append(f"{d.name}: {exc}")

        bp = d / "backend-probes.json"
        if bp.is_file():
            try:
                bdoc = json.loads(bp.read_text(encoding="utf-8"))
                if not bdoc.get("oracle2_pass"):
                    errors.append(f"{d.name}: backend-probes.json oracle2_pass != true")
                if args.expected_sha and bdoc.get("git_sha") != args.expected_sha:
                    errors.append(f"{d.name}: backend-probes.json git_sha={bdoc.get('git_sha')} != {args.expected_sha}")
            except Exception as exc:
                errors.append(f"{d.name}: backend-probes.json illisible ({exc})")

        sm = d / "summary.md"
        if sm.is_file():
            stxt = sm.read_text(encoding="utf-8", errors="replace")
            if args.expected_sha and f"`{args.expected_sha}`" not in stxt:
                errors.append(f"{d.name}: summary.md ne cite pas le SHA attendu `{args.expected_sha}`")
            if "**PASS**" not in stxt:
                errors.append(f"{d.name}: summary.md ne porte pas le statut **PASS**")
            if "Preuve de création manuelle" not in stxt and "Zéro Triche" not in stxt:
                errors.append(f"{d.name}: summary.md ne porte pas la section Preuve de création manuelle / Zéro Triche")

    # 3. Contrôle functional-matrix.json (100 % PASS, 0 skip)
    fm = root / "functional-matrix.json"
    if fm.is_file():
        fdoc = json.loads(fm.read_text(encoding="utf-8"))
        summ = fdoc.get("summary") or {}
        if summ.get("branches_failed", 1) != 0 or summ.get("branches_skipped", 1) != 0:
            errors.append(f"functional-matrix.json non 100 % PASS : {summ}")

    # 4. Scan Zero-Leak regex sur tous les fichiers texte de demo/unleash/
    scanned = 0
    for fp in sorted(root.rglob("*")):
        if not fp.is_file() or fp.suffix.lower() not in (".md", ".json", ".txt", ".html", ".log"):
            continue
        scanned += 1
        txt = fp.read_text(encoding="utf-8", errors="replace")
        for pat in SECRET_REGEXES:
            if pat.search(txt):
                errors.append(f"FUITE SECRET REGEX ({pat.pattern}) dans {fp}")

    if errors:
        print(f"[FAIL] {len(errors)} anomalie(s) détectée(s) sur {len(demo_dirs)} dossiers :", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"[PASS] Campagne vidéo 1080p validée : {len(demo_dirs)}/{len(demo_dirs)} vidéos "
        f"(1920x1080 h264 High yuv420p 30fps AAC 48kHz +faststart, durée cumulée {total_duration:.1f}s), "
        f"0 .webm résiduel, 0 .DS_Store, 0 secret sur {scanned} fichiers texte."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
