#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Blocking stable-Rust LLVM coverage runner & ratchet for OVPT Unleash (M296 Phase 1).

Uses official stable Rust 1.94.1 `-C instrument-coverage` (ZERO `RUSTC_BOOTSTRAP`,
ZERO unstable `-Z` flags) with rustup `llvm-tools` (`llvm-profdata` + `llvm-cov`),
exporting file segments (`--skip-functions --skip-expansions`) and measuring strictly
production-only LLVM MIR region (branch/decision) and line coverage:

- Strictly scoped to `crates/<crate>/src/**/*.rs` in the configured crate set
  (never `target/`, never `tests/`, never `*_tests.rs`/`*_test.rs`/`tests.rs`,
  never stdlib or cargo cache).
- Strictly excludes inline `#[cfg(test)]` blocks and standalone `#[test]` /
  `#[tokio::test]` items from both numerator and denominator via Rust-aware
  delimiter lexing over LLVM coverage segments.
- Supports explicit, documented exclusions (`documented_exclusions` / `exclude_globs`)
  for non-hermetic live OS / external DB / daemon-loop glue covered by `ci.yml` or
  live Homelab DEV/QA E2E.

Works identically on macOS arm64 (local) and GitHub Actions `ubuntu-24.04`.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import fnmatch
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

_TEST_ATTR_RE = re.compile(
    r"^\s*#\[(?:cfg\((?:test|all\(test\b[^)]*\))\)|(?:tokio::)?test\b)"
)


def resolve_llvm_tools_bin() -> Path:
    """Locate `llvm-profdata` and `llvm-cov` inside the active rustup sysroot."""
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    vv = subprocess.check_output(["rustc", "-vV"], text=True)
    host = ""
    for line in vv.splitlines():
        if line.startswith("host:"):
            host = line.split(":", 1)[1].strip()
            break
    if not host:
        raise RuntimeError("Unable to determine rustc host triple from `rustc -vV`.")
    llvm_bin = Path(sysroot) / "lib" / "rustlib" / host / "bin"
    for tool in ("llvm-profdata", "llvm-cov"):
        candidate = llvm_bin / tool
        if not candidate.is_file():
            raise FileNotFoundError(
                f"Missing `{tool}` at {candidate}. Run `rustup component add llvm-tools`."
            )
    return llvm_bin


def _tokenize_rust_delimiters(source_text: str) -> list[tuple[int, str]]:
    """Lex Rust source to extract structural `{`, `}`, `;` with 1-based line numbers.

    Skips line comments (`//`), nested block comments (`/* ... */`), raw string
    literals (`r#"..."#`, `br#"..."#`, `cr#"..."#`), regular string literals
    (`"..."`), and char/byte literals (`'{'`, `'\''`) without confusing lifetimes
    like `'a` or `'static`.
    """
    tokens: list[tuple[int, str]] = []
    n = len(source_text)
    i = 0
    line = 1

    while i < n:
        ch = source_text[i]
        if ch == "\n":
            line += 1
            i += 1
            continue
        # Line comment
        if ch == "/" and i + 1 < n and source_text[i + 1] == "/":
            i += 2
            while i < n and source_text[i] != "\n":
                i += 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and source_text[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if source_text[i] == "\n":
                    line += 1
                    i += 1
                elif source_text[i] == "/" and i + 1 < n and source_text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source_text[i] == "*" and i + 1 < n and source_text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_prefix = 0
        prev_is_ident = i > 0 and (source_text[i - 1].isalnum() or source_text[i - 1] == "_")
        if not prev_is_ident:
            if ch == "r":
                raw_prefix = 1
            elif ch in ("b", "c") and i + 1 < n and source_text[i + 1] == "r":
                raw_prefix = 2
        if raw_prefix:
            j = i + raw_prefix
            hashes = 0
            while j < n and source_text[j] == "#":
                hashes += 1
                j += 1
            if j < n and source_text[j] == '"':
                j += 1
                end_marker = '"' + ("#" * hashes)
                end_idx = source_text.find(end_marker, j)
                if end_idx == -1:
                    line += source_text[j:].count("\n")
                    i = n
                else:
                    line += source_text[j:end_idx].count("\n")
                    i = end_idx + len(end_marker)
                continue
        # Regular string literal
        if ch == '"':
            i += 1
            while i < n:
                c = source_text[i]
                if c == "\n":
                    line += 1
                    i += 1
                elif c == "\\":
                    if i + 1 < n and source_text[i + 1] == "\n":
                        line += 1
                    i += 2
                elif c == '"':
                    i += 1
                    break
                else:
                    i += 1
            continue
        # Char / byte literal (distinct from lifetimes `'a` / `'static`)
        if ch == "'":
            if i + 1 < n and source_text[i + 1] == "\\":
                j = i + 2
                while j < n and source_text[j] != "'" and source_text[j] != "\n":
                    j += 1
                if j < n and source_text[j] == "'":
                    i = j + 1
                    continue
            elif i + 2 < n and source_text[i + 1] != "\n" and source_text[i + 2] == "'":
                i += 3
                continue
            i += 1
            continue
        if ch in "{};":
            tokens.append((line, ch))
        i += 1
    return tokens


def compute_inline_test_lines(source_text: str) -> set[int]:
    """Return 1-based line numbers belonging to `#[cfg(test)]` or `#[test]` items."""
    lines = source_text.splitlines()
    tokens = _tokenize_rust_delimiters(source_text)
    test_lines: set[int] = set()
    n = len(lines)
    num_toks = len(tokens)
    tok_idx = 0
    i = 0

    while i < n:
        if _TEST_ATTR_RE.match(lines[i]):
            start_line = i + 1
            j = i
            while j < n and (
                lines[j].lstrip().startswith("#[")
                or lines[j].lstrip().startswith("//")
                or not lines[j].strip()
            ):
                j += 1
            item_start_line = j + 1
            while tok_idx < num_toks and tokens[tok_idx][0] < item_start_line:
                tok_idx += 1
            brace_depth = 0
            seen_brace = False
            end_line = item_start_line
            k = tok_idx
            while k < num_toks:
                tline, tch = tokens[k]
                if tch == "{":
                    brace_depth += 1
                    seen_brace = True
                elif tch == "}":
                    brace_depth -= 1
                    if seen_brace and brace_depth <= 0:
                        end_line = tline
                        k += 1
                        break
                elif tch == ";" and not seen_brace:
                    end_line = tline
                    k += 1
                    break
                k += 1
            for ln in range(start_line, end_line + 1):
                test_lines.add(ln)
            tok_idx = k
            i = max(end_line, j + 1)
        else:
            i += 1
    return test_lines


def count_production_segments(
    segments: list[list[Any]],
    excluded_lines: set[int],
) -> tuple[int, int, int, int]:
    """Compute (regions_covered, regions_total, lines_covered, lines_total) excluding `excluded_lines`."""
    reg_total = 0
    reg_covered = 0
    line_counts: dict[int, int] = {}
    num_segs = len(segments)

    for idx, seg in enumerate(segments):
        line = int(seg[0])
        count = int(seg[2])
        has_count = bool(seg[3])
        is_entry = bool(seg[4])
        is_gap = bool(seg[5]) if len(seg) > 5 else False

        if is_entry and not is_gap and line not in excluded_lines:
            reg_total += 1
            if count > 0:
                reg_covered += 1

        if has_count and not is_gap:
            if idx + 1 < num_segs:
                next_line = int(segments[idx + 1][0])
                next_col = int(segments[idx + 1][1])
                last_line = next_line - 1 if (next_col == 1 and next_line > line) else next_line
            else:
                last_line = line
            for ln in range(line, last_line + 1):
                if ln in excluded_lines:
                    continue
                prev = line_counts.get(ln)
                if prev is None or count > prev:
                    line_counts[ln] = count

    line_total = len(line_counts)
    line_covered = sum(1 for v in line_counts.values() if v > 0)
    return reg_covered, reg_total, line_covered, line_total


def _normalize_rel_path(filename: str, repo_root: Path) -> str | None:
    """Map an llvm-cov filename to a POSIX path relative to `repo_root`, or None if external."""
    raw = filename.replace("\\", "/")
    root_posix = repo_root.resolve().as_posix().rstrip("/")
    raw_path = Path(filename)
    try:
        resolved = raw_path.resolve().as_posix()
    except OSError:
        resolved = raw

    for candidate in (resolved, raw):
        if candidate.startswith(root_posix + "/"):
            return candidate[len(root_posix) + 1 :]
        if "/crates/" in candidate:
            suffix = "crates/" + candidate.split("/crates/", 1)[1]
            if (repo_root / suffix).is_file():
                return suffix
    return None


def _matches_any(rel_path: str, patterns: list[str]) -> bool:
    for pat in patterns:
        if fnmatch.fnmatchcase(rel_path, pat):
            return True
    return False


def is_test_source_path(rel_path: str) -> bool:
    """Return True if a repo-relative path points to a test or fixture file."""
    parts = rel_path.split("/")
    name = parts[-1]
    if "/tests/" in rel_path or parts[0] == "tests" or "tests" in parts[:-1]:
        return True
    if name in ("tests.rs", "fixture.rs") or name.endswith(("_tests.rs", "_test.rs")):
        return True
    return False


def match_documented_exclusion(
    rel_path: str,
    documented_exclusions: list[dict[str, str]] | None,
) -> dict[str, str] | None:
    """Return the first matching documented exclusion entry, or None."""
    if not documented_exclusions:
        return None
    for item in documented_exclusions:
        pattern = str(item.get("path", "")).strip()
        if not pattern:
            continue
        if rel_path == pattern or fnmatch.fnmatchcase(rel_path, pattern):
            return {"path": rel_path, "pattern": pattern, "reason": str(item.get("reason", ""))}
    return None


def is_scoped_production_source(
    rel_path: str | None,
    *,
    crates: list[str],
    include_globs: list[str] | None = None,
    exclude_globs: list[str] | None = None,
    documented_exclusions: list[dict[str, str]] | None = None,
) -> bool:
    """Return True iff `rel_path` is a scoped production Rust source file (never tests/stdlib)."""
    if not rel_path or not rel_path.endswith(".rs"):
        return False
    if not rel_path.startswith("crates/"):
        return False
    parts = rel_path.split("/")
    if len(parts) < 4 or parts[2] != "src":
        return False
    crate_name = parts[1]
    if crate_name not in crates:
        return False
    if is_test_source_path(rel_path):
        return False
    if include_globs and not _matches_any(rel_path, include_globs):
        return False
    if exclude_globs and _matches_any(rel_path, exclude_globs):
        return False
    if match_documented_exclusion(rel_path, documented_exclusions) is not None:
        return False
    return True


def aggregate_llvm_cov_export(
    export_payload: dict[str, Any],
    *,
    repo_root: Path,
    crates: list[str],
    include_globs: list[str] | None = None,
    exclude_globs: list[str] | None = None,
    documented_exclusions: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    """Filter an `llvm-cov export` JSON payload to strictly production-only Rust code."""
    data_list = export_payload.get("data")
    if not isinstance(data_list, list) or not data_list:
        raise ValueError("Invalid llvm-cov export JSON: missing non-empty `data` array.")
    files = data_list[0].get("files")
    if not isinstance(files, list):
        raise ValueError("Invalid llvm-cov export JSON: missing `data[0].files` array.")

    totals = {
        "regions": {"count": 0, "covered": 0, "notcovered": 0},
        "branches": {"count": 0, "covered": 0, "notcovered": 0},
        "lines": {"count": 0, "covered": 0},
    }
    per_crate: dict[str, dict[str, Any]] = {
        c: {
            "files": 0,
            "regions_covered": 0,
            "regions_total": 0,
            "branches_covered": 0,
            "branches_total": 0,
            "lines_covered": 0,
            "lines_total": 0,
        }
        for c in crates
    }
    per_file: list[dict[str, Any]] = []
    seen_rel: set[str] = set()
    excluded_test_files = 0
    excluded_documented: list[dict[str, str]] = []
    excluded_by_glob: list[str] = []
    inline_test_files_trimmed = 0

    for entry in files:
        fn = entry.get("filename", "")
        rel = _normalize_rel_path(fn, repo_root)
        if not rel or not rel.endswith(".rs") or not rel.startswith("crates/"):
            continue
        parts = rel.split("/")
        if len(parts) < 4:
            continue
        crate_name = parts[1]
        if crate_name not in crates:
            continue
        if parts[2] != "src" or is_test_source_path(rel):
            excluded_test_files += 1
            continue
        if rel in seen_rel:
            continue

        if include_globs and not _matches_any(rel, include_globs):
            continue

        doc_match = match_documented_exclusion(rel, documented_exclusions)
        if doc_match is not None:
            seen_rel.add(rel)
            excluded_documented.append(doc_match)
            continue

        if exclude_globs and _matches_any(rel, exclude_globs):
            seen_rel.add(rel)
            excluded_by_glob.append(rel)
            continue

        seen_rel.add(rel)

        src_file = repo_root / rel
        excluded_lines: set[int] = set()
        if src_file.is_file():
            try:
                excluded_lines = compute_inline_test_lines(
                    src_file.read_text(encoding="utf-8", errors="replace")
                )
            except OSError:
                excluded_lines = set()

        segments = entry.get("segments")
        if isinstance(segments, list) and segments:
            r_cov, r_cnt, l_cov, l_cnt = count_production_segments(segments, excluded_lines)
            if excluded_lines:
                inline_test_files_trimmed += 1
        else:
            summary = entry.get("summary", {})
            rg = summary.get("regions", {})
            ln = summary.get("lines", {})
            r_cnt = int(rg.get("count", 0))
            r_cov = int(rg.get("covered", 0))
            l_cnt = int(ln.get("count", 0))
            l_cov = int(ln.get("covered", 0))

        r_miss = max(0, r_cnt - r_cov)

        totals["regions"]["count"] += r_cnt
        totals["regions"]["covered"] += r_cov
        totals["regions"]["notcovered"] += r_miss
        totals["branches"]["count"] += r_cnt
        totals["branches"]["covered"] += r_cov
        totals["branches"]["notcovered"] += r_miss
        totals["lines"]["count"] += l_cnt
        totals["lines"]["covered"] += l_cov

        c_row = per_crate[crate_name]
        c_row["files"] += 1
        c_row["regions_covered"] += r_cov
        c_row["regions_total"] += r_cnt
        c_row["branches_covered"] += r_cov
        c_row["branches_total"] += r_cnt
        c_row["lines_covered"] += l_cov
        c_row["lines_total"] += l_cnt

        r_pct = round((100.0 * r_cov / r_cnt), 2) if r_cnt else 100.0
        l_pct = round((100.0 * l_cov / l_cnt), 2) if l_cnt else 100.0

        per_file.append(
            {
                "path": rel,
                "regions_covered": r_cov,
                "regions_total": r_cnt,
                "regions_missed": r_miss,
                "region_pct": r_pct,
                "branches_covered": r_cov,
                "branches_total": r_cnt,
                "branches_missed": r_miss,
                "branch_pct": r_pct,
                "lines_covered": l_cov,
                "lines_total": l_cnt,
                "line_pct": l_pct,
                "inline_test_lines_excluded": len(excluded_lines),
            }
        )

    def _pct(cov: int, tot: int) -> float:
        return round((100.0 * cov / tot), 2) if tot > 0 else 0.0

    for c_row in per_crate.values():
        rp = _pct(c_row["regions_covered"], c_row["regions_total"])
        c_row["region_pct"] = rp
        c_row["branch_pct"] = rp
        c_row["line_pct"] = _pct(c_row["lines_covered"], c_row["lines_total"])

    region_pct = _pct(totals["regions"]["covered"], totals["regions"]["count"])
    line_pct = _pct(totals["lines"]["covered"], totals["lines"]["count"])

    per_file.sort(key=lambda item: (-item["regions_missed"], item["path"]))

    return {
        "metric_basis": "llvm-mir-regions-prod-only",
        "inline_cfg_test_excluded": True,
        "files_counted": len(per_file),
        "branch_coverage_pct": region_pct,
        "region_coverage_pct": region_pct,
        "line_coverage_pct": line_pct,
        "totals": totals,
        "per_crate": per_crate,
        "files": per_file,
        "inline_test_files_trimmed": inline_test_files_trimmed,
        "excluded_test_files_count": excluded_test_files,
        "excluded_documented": sorted(excluded_documented, key=lambda x: x["path"]),
        "excluded_by_glob": sorted(excluded_by_glob),
    }


def evaluate_ratchet(
    aggregated: dict[str, Any],
    *,
    min_branch_pct: float,
    min_line_pct: float,
    per_crate_min_branch_pct: dict[str, float] | None = None,
) -> tuple[bool, list[str]]:
    """Evaluate fail-closed ratchet thresholds on aggregated prod-only coverage results."""
    errors: list[str] = []
    if aggregated.get("files_counted", 0) < 1:
        errors.append("Zero production Rust source files measured (invalid scope or empty build).")
    r_total = int(
        aggregated.get("totals", {})
        .get("regions", aggregated.get("totals", {}).get("branches", {}))
        .get("count", 0)
    )
    if r_total < 1:
        errors.append(
            "Zero LLVM region instrumentation points found (ensure `-C instrument-coverage` is active)."
        )
    branch_pct = float(aggregated.get("branch_coverage_pct", 0.0))
    line_pct = float(aggregated.get("line_coverage_pct", 0.0))
    if branch_pct + 1e-9 < min_branch_pct:
        errors.append(
            f"Backend prod-only region/branch coverage {branch_pct:.2f}% < ratchet threshold {min_branch_pct:.2f}%"
        )
    if line_pct + 1e-9 < min_line_pct:
        errors.append(
            f"Backend prod-only line coverage {line_pct:.2f}% < ratchet threshold {min_line_pct:.2f}%"
        )
    if per_crate_min_branch_pct:
        per_crate = aggregated.get("per_crate", {})
        for crate, floor in sorted(per_crate_min_branch_pct.items()):
            row = per_crate.get(crate)
            if row is None or row.get("files", 0) == 0:
                errors.append(f"Crate `{crate}` missing from coverage report (floor {floor:.2f}%).")
                continue
            cpct = float(row.get("branch_pct", row.get("region_pct", 0.0)))
            if cpct + 1e-9 < floor:
                errors.append(
                    f"Crate `{crate}` prod-only region/branch coverage {cpct:.2f}% < floor {floor:.2f}%"
                )
    return len(errors) == 0, errors


def _extract_package_name(msg: dict[str, Any]) -> str:
    """Extract Cargo package name across Cargo 1.77+ (`path+file:///.../crate#1.0.0`) and legacy pkgid formats."""
    manifest = str(msg.get("manifest_path", "")).replace("\\", "/")
    if "/crates/" in manifest and manifest.endswith("/Cargo.toml"):
        return manifest.split("/crates/", 1)[1].split("/", 1)[0]
    pkg_id = str(msg.get("package_id", ""))
    m = re.search(r"#([A-Za-z0-9_-]+)@", pkg_id)
    if m:
        return m.group(1)
    m = re.search(r"/([A-Za-z0-9_-]+)#", pkg_id)
    if m:
        return m.group(1)
    return pkg_id.split(" ", 1)[0]


def discover_test_binaries(build_json_lines: list[str], *, allowed_packages: set[str]) -> list[str]:
    """Extract compiled test executables from `cargo test --no-run --message-format=json`."""
    bins: list[str] = []
    seen: set[str] = set()
    for line in build_json_lines:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        exe = msg.get("executable")
        if not exe or not msg.get("profile", {}).get("test"):
            continue
        pkg_name = _extract_package_name(msg)
        if allowed_packages and pkg_name not in allowed_packages:
            continue
        if exe not in seen:
            seen.add(exe)
            bins.append(exe)
    return bins


def run_coverage_measurement(
    *,
    repo_root: Path,
    crates: list[str],
    include_globs: list[str] | None,
    exclude_globs: list[str] | None,
    documented_exclusions: list[dict[str, str]] | None,
    skip_filters: list[str],
    cargo_wrapper: list[str],
    locked: bool,
    test_threads: int,
    parallel_bins: int = 4,
    extra_cargo_args: list[str] | None = None,
    save_export: Path | None = None,
    reuse_export: Path | None = None,
) -> dict[str, Any]:
    """Compile scoped crates with stable `-C instrument-coverage`, run tests, and export JSON."""
    t0 = time.monotonic()

    if reuse_export is not None:
        export_payload = json.loads(reuse_export.read_text(encoding="utf-8"))
        executed_bins = 0
    else:
        llvm_bin = resolve_llvm_tools_bin()

        env = os.environ.copy()
        env.pop("UNLEASH_LIVE_TESTS", None)
        # Never rely on unstable RUSTC_BOOTSTRAP or -Z flags.
        env.pop("RUSTC_BOOTSTRAP", None)
        existing_flags = env.get("RUSTFLAGS", "").strip()
        cov_flag = "-C instrument-coverage"
        if cov_flag not in existing_flags:
            env["RUSTFLAGS"] = f"{existing_flags} {cov_flag}".strip() if existing_flags else cov_flag
        env.setdefault("CARGO_INCREMENTAL", "0")
        env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
        env.setdefault("CARGO_PROFILE_TEST_DEBUG", "0")

        build_cmd: list[str] = [*cargo_wrapper, "cargo", "test", "--no-run", "--message-format=json"]
        if locked:
            build_cmd.append("--locked")
        for crate in crates:
            build_cmd.extend(["-p", crate])
        if extra_cargo_args:
            build_cmd.extend(extra_cargo_args)

        build_proc = subprocess.run(
            build_cmd,
            cwd=repo_root,
            env=env,
            capture_output=True,
            text=True,
        )
        if build_proc.returncode != 0:
            sys.stderr.write(build_proc.stderr)
            raise RuntimeError(
                f"Instrumented cargo build failed with exit code {build_proc.returncode}."
            )

        test_bins = discover_test_binaries(
            build_proc.stdout.splitlines(), allowed_packages=set(crates)
        )
        if not test_bins:
            raise RuntimeError(f"No compiled test binaries found for crates: {crates}")

        with tempfile.TemporaryDirectory(prefix="unleash-llvm-cov-") as tmp_dir:
            tmp_path = Path(tmp_dir)

            def _run_one(item: tuple[int, str]) -> str:
                idx, bin_path = item
                run_env = env.copy()
                run_env["LLVM_PROFILE_FILE"] = str(tmp_path / f"cov-{idx:04d}-%p-%m.profraw")
                cmd = [bin_path, "--quiet", f"--test-threads={test_threads}"]
                for sk in skip_filters:
                    cmd.extend(["--skip", sk])
                res = subprocess.run(
                    cmd, cwd=repo_root, env=run_env, capture_output=True, text=True
                )
                if res.returncode != 0:
                    raise RuntimeError(
                        f"Test binary failed (rc={res.returncode}): {bin_path}\n"
                        f"{res.stdout}\n{res.stderr}"
                    )
                return bin_path

            workers = max(1, min(parallel_bins, len(test_bins)))
            executed_bins = 0
            with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
                futs = [pool.submit(_run_one, (i, b)) for i, b in enumerate(test_bins)]
                for fut in concurrent.futures.as_completed(futs):
                    fut.result()
                    executed_bins += 1

            profraws = sorted(str(p) for p in tmp_path.glob("*.profraw"))
            if not profraws:
                raise RuntimeError("No .profraw files produced during test execution.")
            profdata = tmp_path / "merged.profdata"
            subprocess.run(
                [
                    str(llvm_bin / "llvm-profdata"),
                    "merge",
                    "-sparse",
                    *profraws,
                    "-o",
                    str(profdata),
                ],
                check=True,
                capture_output=True,
                text=True,
            )

            export_cmd = [
                str(llvm_bin / "llvm-cov"),
                "export",
                "--skip-functions",
                "--skip-expansions",
                r"--ignore-filename-regex=(/\.cargo/|/rustc/|/rustup/|/target/)",
                f"--instr-profile={profdata}",
                test_bins[0],
            ]
            for extra in test_bins[1:]:
                export_cmd.extend(["--object", extra])

            export_proc = subprocess.run(export_cmd, check=True, capture_output=True, text=True)
            if save_export is not None:
                save_export.parent.mkdir(parents=True, exist_ok=True)
                save_export.write_text(export_proc.stdout, encoding="utf-8")
            export_payload = json.loads(export_proc.stdout)

    aggregated = aggregate_llvm_cov_export(
        export_payload,
        repo_root=repo_root,
        crates=crates,
        include_globs=include_globs,
        exclude_globs=exclude_globs,
        documented_exclusions=documented_exclusions,
    )
    aggregated["duration_seconds"] = round(time.monotonic() - t0, 2)
    aggregated["test_binaries_executed"] = executed_bins
    return aggregated


def load_config(config_path: Path) -> dict[str, Any]:
    raw = json.loads(config_path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Coverage config must be a JSON object: {config_path}")
    return raw


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run stable-Rust LLVM prod-only coverage & blocking ratchet on scoped Unleash crates."
    )
    parser.add_argument(
        "--config",
        type=Path,
        default=Path("tools/ci/cve-shield-coverage-config.json"),
        help="Path to coverage scope and ratchet config JSON.",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path("."),
        help="Repository root directory.",
    )
    parser.add_argument(
        "--enforce-ratchet",
        action="store_true",
        help="Exit non-zero if measured coverage falls below configured thresholds.",
    )
    parser.add_argument(
        "--cargo-wrapper",
        default="",
        help="Optional wrapper command prefix for cargo (e.g. with-cargo-slot.sh).",
    )
    parser.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Optional path to write full JSON summary.",
    )
    parser.add_argument(
        "--save-export",
        type=Path,
        default=None,
        help="Optional path to save raw llvm-cov export JSON.",
    )
    parser.add_argument(
        "--reuse-export",
        type=Path,
        default=None,
        help="Optional path to an existing llvm-cov export JSON (skips cargo build/test).",
    )
    parser.add_argument(
        "--crates",
        default="",
        help="Optional comma-separated crate list overriding config `crates`.",
    )
    parser.add_argument(
        "--top-missed",
        type=int,
        default=30,
        help="Print top N files by missed regions (default: 30).",
    )
    parser.add_argument(
        "--no-locked",
        action="store_true",
        help="Omit `--locked` when invoking cargo.",
    )
    parser.add_argument(
        "--test-threads",
        type=int,
        default=4,
        help="Threads per test binary (default: 4).",
    )
    parser.add_argument(
        "--parallel-bins",
        type=int,
        default=4,
        help="Concurrent test binaries to execute (default: 4).",
    )
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    cfg_path = args.config if args.config.is_absolute() else (repo_root / args.config)
    cfg = load_config(cfg_path)

    if args.crates.strip():
        crates = [c.strip() for c in args.crates.split(",") if c.strip()]
    else:
        crates = list(cfg.get("crates", []))
    if not crates:
        print("[FAIL] Config defines no crates.", file=sys.stderr)
        return 2

    include_globs = list(cfg.get("include_globs", [])) or None
    exclude_globs = list(cfg.get("exclude_globs", [])) or None
    documented_exclusions = list(cfg.get("documented_exclusions", [])) or None
    skip_filters = list(
        cfg.get("skip_test_filters", ["live_", "local_ollama_e2e_", "t_f002_mysql_"])
    )
    wrapper = [args.cargo_wrapper] if args.cargo_wrapper.strip() else []

    aggregated = run_coverage_measurement(
        repo_root=repo_root,
        crates=crates,
        include_globs=include_globs,
        exclude_globs=exclude_globs,
        documented_exclusions=documented_exclusions,
        skip_filters=skip_filters,
        cargo_wrapper=wrapper,
        locked=not args.no_locked,
        test_threads=args.test_threads,
        parallel_bins=args.parallel_bins,
        save_export=args.save_export,
        reuse_export=args.reuse_export,
    )

    min_branch = float(cfg.get("ratchet_backend_branch_pct", 80.0))
    min_line = float(cfg.get("ratchet_backend_line_pct", 80.0))
    per_crate_floors = {
        str(k): float(v) for k, v in dict(cfg.get("per_crate_min_branch_pct", {})).items()
    }

    ok, errors = evaluate_ratchet(
        aggregated,
        min_branch_pct=min_branch,
        min_line_pct=min_line,
        per_crate_min_branch_pct=per_crate_floors or None,
    )
    aggregated["ratchet"] = {
        "enforced": bool(args.enforce_ratchet),
        "min_branch_pct": min_branch,
        "min_line_pct": min_line,
        "passed": ok,
        "errors": errors,
    }

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(
            json.dumps(aggregated, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )

    print("=== OVPT Unleash Rust LLVM Prod-Only Coverage Summary (MIR Regions & Lines) ===")
    for cname in crates:
        row = aggregated["per_crate"][cname]
        print(
            f"  {cname:24s} files={row['files']:3d}  "
            f"regions={row['regions_covered']:6d}/{row['regions_total']:6d} ({row['region_pct']:6.2f}%)  "
            f"lines={row['lines_covered']:6d}/{row['lines_total']:6d} ({row['line_pct']:6.2f}%)"
        )
    tr = aggregated["totals"]["regions"]
    tl = aggregated["totals"]["lines"]
    print(
        f"TOTAL ({aggregated['files_counted']} prod files, "
        f"{aggregated['inline_test_files_trimmed']} inline #[cfg(test)] trimmed, "
        f"{len(aggregated['excluded_documented'])} documented exclusions, "
        f"{aggregated['duration_seconds']}s): "
        f"regions/branches={tr['covered']}/{tr['count']} ({aggregated['branch_coverage_pct']:.2f}%) | "
        f"lines={tl['covered']}/{tl['count']} ({aggregated['line_coverage_pct']:.2f}%)"
    )

    if args.top_missed > 0:
        print(f"\nTop {args.top_missed} files by missed prod regions:")
        for item in aggregated["files"][: args.top_missed]:
            if item["regions_missed"] <= 0:
                break
            print(
                f"  miss={item['regions_missed']:5d}  "
                f"({item['regions_covered']:5d}/{item['regions_total']:5d} = {item['region_pct']:6.2f}%)  "
                f"{item['path']}"
            )

    if args.enforce_ratchet and not ok:
        for err in errors:
            print(f"[RATCHET FAIL] {err}", file=sys.stderr)
        return 1
    if ok:
        print(
            f"[RATCHET PASS] prod-only regions/branches {aggregated['branch_coverage_pct']:.2f}% >= {min_branch:.2f}% "
            f"| lines {aggregated['line_coverage_pct']:.2f}% >= {min_line:.2f}%"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
