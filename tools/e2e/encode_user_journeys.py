#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Post-production parallèle v5.3 pour OVPT Unleash (`ffmpeg -P 4` + 2 pistes soft `mov_text` + 4 PNG keyframes).

Lit les jobs staged sous `/Volumes/Home/MacStudioData/tmp/unleash-e2-jobs/*.job.json`,
encode en parallèle (`--workers 4`) en :
  - 1920x1080, H.264 High, level 4.1, yuv420p, 30 fps, CRF 18, AAC 48 kHz stereo
  - 0 texte brûlé dans les pixels
  - 2 pistes soft `mov_text` (`fra` default + `eng`) + `+faststart` (`moov < mdat`)
  - 4 keyframes PNG (`<film_stem>.keyframes/01.png` .. `04.png`)
  - Vérification mécanique `ffprobe` + atome binaire `moov < mdat` + mise à jour `.probes.json`
  - Nettoyage absolu : 0 `.webm`, 0 `.DS_Store`, 0 fichier temporaire résiduel.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

JOBS_DIR = Path(os.environ.get("OVPT_UJ_JOBS_DIR", "/Volumes/Home/MacStudioData/tmp/unleash-e2-jobs"))
TS_RE = re.compile(r"^(\d{2}):(\d{2}):(\d{2})\.(\d{3})$")


def parse_vtt_sec(ts: str) -> float:
    m = TS_RE.match(ts.strip())
    if not m:
        return 0.0
    return int(m.group(1)) * 3600 + int(m.group(2)) * 60 + int(m.group(3)) + int(m.group(4)) / 1000.0


def format_vtt_sec(sec: float) -> str:
    total_ms = max(0, round(sec * 1000))
    hh = total_ms // 3_600_000
    mm = (total_ms % 3_600_000) // 60_000
    ss = (total_ms % 60_000) // 1000
    ms = total_ms % 1000
    return f"{hh:02d}:{mm:02d}:{ss:02d}.{ms:03d}"


def clamp_vtt(vtt_path: Path, max_dur_sec: float) -> int:
    raw = vtt_path.read_text(encoding="utf-8")
    lines = raw.splitlines()
    limit = max(2.0, max_dur_sec - 0.15)
    out: list[str] = []
    cues = 0
    prev_end = 0.0
    for line in lines:
        if "-->" in line:
            a, b = [part.strip() for part in line.split("-->", 1)]
            s = parse_vtt_sec(a)
            e = parse_vtt_sec(b)
            if s < prev_end + 0.05 and cues > 0:
                s = prev_end + 0.05
            if s >= limit - 0.45:
                s = max(0.0, limit - 1.4)
            e = min(limit, max(s + 0.55, e))
            prev_end = e
            cues += 1
            out.append(f"{format_vtt_sec(s)} --> {format_vtt_sec(e)}")
        else:
            out.append(line)
    vtt_path.write_text("\n".join(out).rstrip() + "\n", encoding="utf-8")
    return cues


def check_moov_before_mdat(mp4_path: Path) -> tuple[int, int, bool]:
    moov_off = -1
    mdat_off = -1
    size = mp4_path.stat().st_size
    with mp4_path.open("rb") as fh:
        offset = 0
        while offset + 8 <= size:
            fh.seek(offset)
            hdr = fh.read(16)
            if len(hdr) < 8:
                break
            box_size = struct.unpack(">I", hdr[:4])[0]
            box_type = hdr[4:8].decode("ascii", errors="replace")
            if box_size == 1:
                if len(hdr) < 16:
                    break
                box_size = struct.unpack(">Q", hdr[8:16])[0]
            elif box_size == 0:
                box_size = size - offset
            if box_size < 8:
                break
            if box_type == "moov" and moov_off < 0:
                moov_off = offset
            elif box_type == "mdat" and mdat_off < 0:
                mdat_off = offset
            if moov_off >= 0 and mdat_off >= 0:
                break
            offset += box_size
    return moov_off, mdat_off, (moov_off >= 0 and mdat_off > 0 and moov_off < mdat_off)


def ffprobe_json(media_path: Path) -> dict[str, Any]:
    res = subprocess.run(
        ["ffprobe", "-v", "error", "-print_format", "json", "-show_streams", "-show_format", str(media_path)],
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(res.stdout)


def run_cmd(cmd: list[str]) -> None:
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"Command failed ({res.returncode}): {' '.join(cmd[:6])} :: {res.stderr[-600:]}")


def process_job(job_path: Path) -> dict[str, Any]:
    job = json.loads(job_path.read_text(encoding="utf-8"))
    film_stem: str = job["film_stem"]
    staged_webm = Path(job["staged_webm"])
    mp4_abs = Path(job["mp4_abs"])
    fr_vtt_abs = Path(job["fr_vtt_abs"])
    en_vtt_abs = Path(job["en_vtt_abs"])
    probes_json_abs = Path(job["probes_json_abs"])
    keyframes_dir_abs = Path(job["keyframes_dir_abs"])

    if not staged_webm.is_file():
        raise FileNotFoundError(f"Staged webm missing for {film_stem}: {staged_webm}")
    if not fr_vtt_abs.is_file() or not en_vtt_abs.is_file():
        raise FileNotFoundError(f"Missing .fr.vtt/.en.vtt for {film_stem}")

    mp4_abs.parent.mkdir(parents=True, exist_ok=True)
    keyframes_dir_abs.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix=f"uj-enc-{film_stem[:24]}-") as tmpdir:
        tmp_video = Path(tmpdir) / "video_only.mp4"
        # Pass 1: crystal-clear 1080p H.264 High CRF 18 30fps yuv420p + silent AAC 48kHz (0 burned text)
        run_cmd([
            "ffmpeg", "-y", "-loglevel", "error",
            "-i", str(staged_webm),
            "-f", "lavfi", "-i", "anullsrc=channel_layout=stereo:sample_rate=48000",
            "-map", "0:v:0", "-map", "1:a:0",
            "-shortest", "-sn",
            "-vf", "scale=1920:1080:force_original_aspect_ratio=decrease:flags=lanczos,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=#FAFAF8,fps=30,format=yuv420p",
            "-c:v", "libx264", "-profile:v", "high", "-level:v", "4.1",
            "-pix_fmt", "yuv420p", "-crf", "18", "-preset", "fast",
            "-c:a", "aac", "-ar", "48000", "-b:a", "128k",
            str(tmp_video),
        ])

        p1 = ffprobe_json(tmp_video)
        dur_sec = float(p1.get("format", {}).get("duration", 0.0))
        if dur_sec < 2.0:
            raise RuntimeError(f"Video duration too short ({dur_sec:.2f}s) for {film_stem}")

        fr_cues = clamp_vtt(fr_vtt_abs, dur_sec)
        en_cues = clamp_vtt(en_vtt_abs, dur_sec)
        if fr_cues < 1 or en_cues < 1:
            raise RuntimeError(f"Empty VTT cues for {film_stem} (fr={fr_cues}, en={en_cues})")

        # Pass 2: lossless stream copy + 2 soft mov_text subtitle tracks (fra default + eng) + faststart
        run_cmd([
            "ffmpeg", "-y", "-loglevel", "error",
            "-i", str(tmp_video),
            "-sub_charenc", "UTF-8", "-i", str(fr_vtt_abs),
            "-sub_charenc", "UTF-8", "-i", str(en_vtt_abs),
            "-map", "0:v:0", "-map", "0:a:0", "-map", "1:0", "-map", "2:0",
            "-c:v", "copy", "-c:a", "copy", "-c:s", "mov_text",
            "-metadata:s:s:0", "language=fra",
            "-metadata:s:s:0", "title=Français",
            "-disposition:s:0", "default",
            "-metadata:s:s:1", "language=eng",
            "-metadata:s:s:1", "title=English",
            "-disposition:s:1", "0",
            "-movflags", "+faststart",
            str(mp4_abs),
        ])

        # Extract 4 PNG keyframes (01.png .. 04.png) for HARD VISUAL GATE
        # Clean stale pngs first
        for old_png in keyframes_dir_abs.glob("*.png"):
            old_png.unlink(missing_ok=True)
        fractions = [("01.png", 0.12), ("02.png", 0.40), ("03.png", 0.70), ("04.png", 0.90)]
        keyframes_meta: list[dict[str, Any]] = []
        for fname, frac in fractions:
            ts = round(max(0.5, min(dur_sec - 0.3, dur_sec * frac)), 2)
            out_png = keyframes_dir_abs / fname
            run_cmd([
                "ffmpeg", "-y", "-loglevel", "error",
                "-ss", f"{ts:.2f}",
                "-i", str(mp4_abs),
                "-frames:v", "1",
                str(out_png),
            ])
            sz = out_png.stat().st_size if out_png.is_file() else 0
            if sz < 5_000:
                raise RuntimeError(f"Keyframe {out_png} too small ({sz} bytes)")
            keyframes_meta.append({"file": fname, "time_s": ts, "bytes": sz})

    # Hard mechanical ffprobe & atom verification
    final_probe = ffprobe_json(mp4_abs)
    streams = final_probe.get("streams", [])
    v_streams = [s for s in streams if s.get("codec_type") == "video"]
    a_streams = [s for s in streams if s.get("codec_type") == "audio"]
    s_streams = [s for s in streams if s.get("codec_type") == "subtitle"]

    if len(v_streams) != 1:
        raise RuntimeError(f"Expected 1 video stream in {mp4_abs}, got {len(v_streams)}")
    v = v_streams[0]
    assert v.get("width") == 1920 and v.get("height") == 1080, f"Bad resolution: {v.get('width')}x{v.get('height')}"
    assert v.get("codec_name") == "h264", f"Bad video codec: {v.get('codec_name')}"
    assert v.get("profile") == "High", f"Bad profile: {v.get('profile')}"
    assert v.get("pix_fmt") == "yuv420p", f"Bad pix_fmt: {v.get('pix_fmt')}"
    assert len(a_streams) == 1 and a_streams[0].get("codec_name") == "aac", "Missing AAC audio"
    assert len(s_streams) == 2, f"Expected 2 subtitle streams, got {len(s_streams)}"
    sub_langs = [s.get("tags", {}).get("language", "") for s in s_streams]
    sub_codecs = [s.get("codec_name", "") for s in s_streams]
    assert sub_langs == ["fra", "eng"], f"Bad subtitle langs: {sub_langs}"
    assert sub_codecs == ["mov_text", "mov_text"], f"Bad subtitle codecs: {sub_codecs}"
    assert s_streams[0].get("disposition", {}).get("default") == 1, "fra track must be default"

    moov_off, mdat_off, faststart_ok = check_moov_before_mdat(mp4_abs)
    assert faststart_ok, f"faststart failed (moov={moov_off}, mdat={mdat_off})"

    final_dur = round(float(final_probe.get("format", {}).get("duration", dur_sec)), 2)
    ff_summary = {
        "width": v["width"],
        "height": v["height"],
        "video_codec": v["codec_name"],
        "video_profile": v["profile"],
        "pix_fmt": v["pix_fmt"],
        "fps": v.get("avg_frame_rate") or v.get("r_frame_rate") or "30/1",
        "audio_codec": a_streams[0]["codec_name"],
        "audio_sample_rate": str(a_streams[0].get("sample_rate", "48000")),
        "subtitle_count": len(s_streams),
        "subtitle_langs": sub_langs,
        "subtitle_codecs": sub_codecs,
        "subtitle_fra_default": True,
        "duration_sec": final_dur,
        "size_bytes": mp4_abs.stat().st_size,
        "moov_offset": moov_off,
        "mdat_offset": mdat_off,
        "faststart_ok": faststart_ok,
        "keyframes": keyframes_meta,
    }

    if probes_json_abs.is_file():
        pdoc = json.loads(probes_json_abs.read_text(encoding="utf-8"))
        pdoc["ffprobe"] = ff_summary
        probes_json_abs.write_text(json.dumps(pdoc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    # Purge staged webm & job file -> 0 .webm anywhere!
    staged_webm.unlink(missing_ok=True)
    job_path.unlink(missing_ok=True)
    return {"film_stem": film_stem, "duration_sec": final_dur, "size_bytes": ff_summary["size_bytes"], "ok": True}


def main() -> int:
    parser = argparse.ArgumentParser(description="Parallel v5.3 encoder & 4-keyframe extractor for OVPT Unleash")
    parser.add_argument("--workers", type=int, default=4, help="Parallel ffmpeg workers (default 4)")
    parser.add_argument("--filter", type=str, default="", help="Optional substring filter on job filenames")
    args = parser.parse_args()

    jobs = sorted(JOBS_DIR.glob("*.job.json"))
    if args.filter:
        jobs = [j for j in jobs if args.filter in j.name]
    if not jobs:
        print(f"[INFO] No pending *.job.json in {JOBS_DIR}")
        return 0

    print(f"[INFO] Encoding {len(jobs)} job(s) with {args.workers} parallel workers...")
    errors: list[str] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        futs = {pool.submit(process_job, jp): jp for jp in jobs}
        for fut in concurrent.futures.as_completed(futs):
            jp = futs[fut]
            try:
                res = fut.result()
                print(
                    f"  [PASS] {res['film_stem']} — {res['duration_sec']:.2f}s, "
                    f"{res['size_bytes'] / (1024 * 1024):.2f} MiB, 2 mov_text (fra+eng), 4 PNGs, +faststart"
                )
            except Exception as exc:
                msg = f"{jp.name}: {exc}"
                errors.append(msg)
                print(f"  [FAIL] {msg}", file=sys.stderr)

    if errors:
        print(f"[ERROR] {len(errors)} encoding failure(s)", file=sys.stderr)
        return 1
    print(f"[OK] {len(jobs)}/{len(jobs)} videos encoded & verified.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
