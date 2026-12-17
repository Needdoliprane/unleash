#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Assemble une bande-annonce Full HD 1080p (`HIGHLIGHT_REEL_1080p.mp4`) à partir des démos phares.

Zéro triche : extrait de vrais segments vidéo `1920×1080` de nos enregistrements Playwright réels
(`demo.mp4`), les normalise en `1920×1080 @ 30fps yuv420p`, les assemble en un seul MP4 H.264 High
CRF 18 `+faststart`, puis vérifie le fichier final avec `ffprobe`.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

DEMO_ROOT = Path("/Volumes/Home/MacStudioData/demo/unleash")
OUTPUT_MP4 = DEMO_ROOT / "HIGHLIGHT_REEL_1080p.mp4"

# (slug, start_sec, duration_sec) — extraits représentatifs des démos phares 1080p
REEL_CLIPS: list[tuple[str, float, float]] = [
    ("28-audit-complet-accessibilite-wcag-mobile-390-tablette-768-et-sombre", 2.0, 7.0),
    ("29-chat-bascule-fournisseur-openai-anthropic-et-export-propre", 6.0, 9.0),
    ("27-workflow-edition-chaude-clonage-diff-et-assistant-ia-reparation", 8.0, 9.0),
    ("08-guardport-securite-et-approbation", 5.0, 8.0),
    ("23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite", 4.0, 8.0),
    ("31-redteam-web-live-413-csrf-origin-et-en-tetes-csp", 2.0, 7.0),
    ("22-workspaces-metier-moindre-privilege-m55", 4.0, 7.0),
    ("34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14", 3.0, 8.0),
    ("35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live", 3.0, 8.0),
    ("36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson", 4.0, 8.0),
    ("37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet", 4.0, 8.0),
    ("38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports", 4.0, 8.0),
    ("39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover", 4.0, 8.0),
    ("40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets", 4.0, 8.0),
    ("41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live", 4.0, 8.0),
    ("42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519", 4.0, 8.0),
    ("43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation", 4.0, 8.0),
    ("44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation", 4.0, 8.0),
    ("45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop", 4.0, 8.0),
    ("46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees", 4.0, 8.0),
    ("47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e", 4.0, 8.0),
    ("48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36", 4.0, 8.0),
    ("49-m86-providers-manuels-openai-anthropic-openrouter-et-panne", 4.0, 8.0),
    ("50-m86-res014-rejeu-normalisation-wal-et-crash-restore", 4.0, 8.0),
    ("51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa", 4.0, 8.0),
    ("20-kubernetes-qa-live-sso-keycloak-et-survie-cluster", 4.0, 7.0),
]


def run_cmd(cmd: list[str]) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"Commande échouée ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr}")
    return proc


def probe_duration(mp4: Path) -> float:
    proc = run_cmd(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            str(mp4),
        ]
    )
    return float(proc.stdout.strip() or "0")


def build_reel() -> Path:
    selected: list[tuple[Path, float, float]] = []
    for slug, start, dur in REEL_CLIPS:
        mp4 = DEMO_ROOT / slug / "demo.mp4"
        if not mp4.is_file():
            continue
        total = probe_duration(mp4)
        if total < 2.0:
            continue
        eff_start = min(start, max(0.0, total - 3.0))
        eff_dur = min(dur, max(2.0, total - eff_start))
        selected.append((mp4, eff_start, eff_dur))

    if len(selected) < 4:
        raise RuntimeError(f"Pas assez de démos disponibles pour le montage ({len(selected)} trouvées)")

    with tempfile.TemporaryDirectory(prefix="unleash-reel-") as td:
        tmp = Path(td)
        seg_paths: list[Path] = []
        for idx, (mp4, start, dur) in enumerate(selected, start=1):
            seg = tmp / f"seg-{idx:02d}.mp4"
            fade_out_start = max(0.0, dur - 0.5)
            vf = (
                "scale=1920:1080:force_original_aspect_ratio=decrease,"
                "pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=#161714,"
                "fps=30,format=yuv420p,"
                f"fade=t=in:st=0:d=0.4,fade=t=out:st={fade_out_start:.2f}:d=0.5"
            )
            run_cmd(
                [
                    "ffmpeg",
                    "-y",
                    "-ss",
                    f"{start:.2f}",
                    "-t",
                    f"{dur:.2f}",
                    "-i",
                    str(mp4),
                    "-f",
                    "lavfi",
                    "-t",
                    f"{dur:.2f}",
                    "-i",
                    "anullsrc=channel_layout=stereo:sample_rate=48000",
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-vf",
                    vf,
                    "-c:v",
                    "libx264",
                    "-profile:v",
                    "high",
                    "-level",
                    "4.1",
                    "-crf",
                    "18",
                    "-preset",
                    "medium",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-ar",
                    "48000",
                    "-b:a",
                    "128k",
                    "-shortest",
                    str(seg),
                ]
            )
            seg_paths.append(seg)

        concat_txt = tmp / "concat.txt"
        concat_txt.write_text(
            "\n".join(f"file '{p.as_posix()}'" for p in seg_paths) + "\n",
            encoding="utf-8",
        )
        tmp_out = tmp / "HIGHLIGHT_REEL_1080p.mp4"
        run_cmd(
            [
                "ffmpeg",
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_txt),
                "-c",
                "copy",
                "-movflags",
                "+faststart",
                str(tmp_out),
            ]
        )

        # Vérification ffprobe stricte (1920x1080, h264 High, yuv420p, audio AAC 48 kHz)
        probe = run_cmd(
            [
                "ffprobe",
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,profile,width,height,pix_fmt,sample_rate:format=duration",
                "-of",
                "json",
                str(tmp_out),
            ]
        )
        info = json.loads(probe.stdout)
        streams = info.get("streams") or []
        v_stream = next((s for s in streams if s.get("codec_type") == "video"), None)
        a_stream = next((s for s in streams if s.get("codec_type") == "audio"), None)
        assert v_stream is not None, f"flux vidéo v:0 absent : {streams}"
        assert a_stream is not None, f"flux audio a:0 absent : {streams}"
        assert v_stream["codec_name"] == "h264", v_stream
        assert v_stream.get("profile") == "High", v_stream
        assert int(v_stream["width"]) == 1920 and int(v_stream["height"]) == 1080, v_stream
        assert v_stream["pix_fmt"] == "yuv420p", v_stream
        assert a_stream["codec_name"] == "aac", a_stream
        assert int(a_stream.get("sample_rate") or 0) == 48000, a_stream
        dur_total = float(info["format"]["duration"])
        OUTPUT_MP4.write_bytes(tmp_out.read_bytes())
        print(
            f"[PASS] Highlight Reel généré : {OUTPUT_MP4} "
            f"({len(selected)} clips, {dur_total:.1f}s, 1920x1080 h264 High yuv420p AAC 48kHz +faststart)"
        )
    return OUTPUT_MP4


if __name__ == "__main__":
    try:
        build_reel()
    except Exception as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        raise SystemExit(1) from exc
