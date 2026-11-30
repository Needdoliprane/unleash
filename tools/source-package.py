#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Assemble a local source package from a Git commit and prepared release metadata."""
import argparse
import gzip
import hashlib
import io
import json
import posixpath
import subprocess
import tarfile
from contextlib import suppress
from pathlib import Path, PurePosixPath

FORBIDDEN_DIRS = {"target", "node_modules", "dist", ".git"}
RELEASE_FILES = {
    "LICENSE",
    "NOTICE",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "README.md",
    "Cargo.lock",
    "apps/gui-renderer/pnpm-lock.yaml",
}
LOCK_FILES = {"Cargo.lock", "pnpm-lock.yaml"}
INPUT_ARTIFACTS = {
    "sbom.cdx.json": "sbom.source-candidate.cdx.json",
    "THIRD-PARTY-LICENSES": "THIRD-PARTY-LICENSES.candidate",
}


def git(*args):
    return subprocess.check_output(["git", *args])


def digest(data):
    return hashlib.sha256(data).hexdigest()


def archive_inventory(archive, prefix):
    entries = {}
    for member in archive:
        name = member.name.rstrip("/")
        directory = prefix.rstrip("/")
        if name == directory and member.isdir():
            continue
        relative = name.removeprefix(prefix)
        parts = PurePosixPath(relative).parts
        if (relative == name or not parts or PurePosixPath(relative).is_absolute()
                or ".." in parts or any(part in FORBIDDEN_DIRS for part in parts)):
            raise ValueError(f"unexpected source archive path {name}")
        if parts[:2] in {
            (".claude", "worktrees"),
            (".claude", "cache"),
            (".claude", "evidence"),
            (".claude", "state"),
            (".claude", "settings.local.json"),
        }:
            raise ValueError(f"local repository state in source archive {name}")
        if ".DS_Store" in parts:
            raise ValueError(f"system metadata file in source archive {name}")
        if any(part.startswith(".env") and part != ".env.example" for part in parts):
            raise ValueError(f"environment file in source archive {name}")
        if relative in entries:
            raise ValueError(f"duplicate source archive path {name}")
        if member.isdir():
            entries[relative] = {"type": "directory", "mode": member.mode}
        elif member.isfile():
            with archive.extractfile(member) as handle:
                content = handle.read()
            entries[relative] = {
                "type": "file", "mode": member.mode, "bytes": len(content), "sha256": digest(content)
            }
        elif member.issym():
            target = posixpath.normpath(posixpath.join(posixpath.dirname(relative), member.linkname))
            if PurePosixPath(member.linkname).is_absolute() or target == ".." or target.startswith("../"):
                raise ValueError(f"source archive link escapes the source tree {name}")
            entries[relative] = {
                "type": "symlink", "mode": member.mode, "target": target, "linkname": member.linkname,
            }
        else:
            raise ValueError(f"unexpected source archive entry type {name}")
    for name, entry in entries.items():
        if entry["type"] == "symlink" and entry["target"] not in entries:
            raise ValueError(f"missing source archive link target {name}")
    return entries


def assemble(raw_git_tar, prefix, artifacts, epoch):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=io.BytesIO(raw_git_tar), mode="r:") as source:
        with gzip.GzipFile(filename="", fileobj=buffer, mode="wb", mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT,
                              pax_headers=source.pax_headers) as package:
                for member in source:
                    if member.isfile():
                        with source.extractfile(member) as handle:
                            package.addfile(member, handle)
                    else:
                        package.addfile(member)
                for name, content in sorted(artifacts.items()):
                    member = tarfile.TarInfo(prefix + name)
                    member.size = len(content)
                    member.mode = 0o644
                    member.mtime = epoch
                    package.addfile(member, io.BytesIO(content))
    return buffer.getvalue()


def write_outputs(directory, archive_name, archive, receipt):
    directory.mkdir(mode=0o700)
    archive_path = directory / archive_name
    receipt_path = directory / "source-package-receipt.json"
    created_paths = []
    try:
        with archive_path.open("xb") as output:
            created_paths.append(archive_path)
            output.write(archive)
        with receipt_path.open("x", encoding="utf-8") as output:
            created_paths.append(receipt_path)
            output.write(receipt + "\n")
    except OSError:
        for path in reversed(created_paths):
            with suppress(OSError):
                path.unlink()
        with suppress(OSError):
            directory.rmdir()
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("commit", help="Git commit to archive from the current checkout")
    parser.add_argument("output", type=Path, help="new directory for the archive and receipt")
    parser.add_argument("--inputs", required=True, type=Path, help="prepared metadata directory")
    args = parser.parse_args()
    commit = git("rev-parse", "--verify", "--end-of-options", f"{args.commit}^{{commit}}").decode("ascii").strip()
    tree = git("rev-parse", f"{commit}^{{tree}}").decode("ascii").strip()
    epoch = int(git("show", "-s", "--format=%ct", commit))
    prefix = f"ovpt-unleash-{commit[:12]}/"
    artifacts = {name: (args.inputs / path).read_bytes() for name, path in INPUT_ARTIFACTS.items()}
    bom = json.loads(artifacts["sbom.cdx.json"])
    if bom["metadata"]["component"]["version"] != commit:
        raise ValueError("archive and CycloneDX pin different commits")
    if not artifacts["THIRD-PARTY-LICENSES"].startswith(f"OVPT Unleash source candidate {commit}\n".encode()):
        raise ValueError("archive and notice text pin different commits")
    graph = json.loads((args.inputs / "source-lock-graph.json").read_bytes())
    if graph["commit"] != commit:
        raise ValueError("archive and lock graph pin different commits")

    raw = git("-c", "tar.umask=0022", "archive", "--format=tar", f"--prefix={prefix}", commit)
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as archive:
        original = archive_inventory(archive, prefix)
    files = {path: entry for path, entry in original.items() if entry["type"] == "file"}
    if set(artifacts) & original.keys() or not RELEASE_FILES <= files.keys():
        raise ValueError("unexpected source release inventory")
    source_locks = {
        path: entry["sha256"]
        for path, entry in files.items()
        if PurePosixPath(path).name in LOCK_FILES
    }
    if source_locks != graph["lock_sha256"]:
        raise ValueError("source archive lock inventory differs from the BOM input")

    packaged = assemble(raw, prefix, artifacts, epoch)
    if packaged != assemble(raw, prefix, artifacts, epoch):
        raise ValueError("source candidate did not reproduce byte for byte")
    with tarfile.open(fileobj=io.BytesIO(packaged), mode="r:gz") as archive:
        assembled = archive_inventory(archive, prefix)
    for name, content in artifacts.items():
        if assembled.pop(name)["sha256"] != digest(content):
            raise ValueError(f"embedded artefact differs {name}")
    if assembled != original:
        raise ValueError("source member content or modes changed while packaging")
    receipt = {
        "status": "candidate",
        "commit": commit,
        "tree": tree,
        "git_tar_sha256": digest(raw),
        "archive_sha256": digest(packaged),
        "archive_bytes": len(packaged),
        "source_files": sum(entry["type"] == "file" for entry in original.values()),
        "source_links": sum(entry["type"] == "symlink" for entry in original.values()),
        "embedded_sha256": {name: digest(content) for name, content in artifacts.items()},
        "lock_sha256": source_locks,
        "reproduced_byte_for_byte": True,
        "source_build": "not_run",
    }
    receipt_text = json.dumps(receipt, indent=2)
    write_outputs(args.output, f"{prefix.rstrip('/')}-source.tar.gz", packaged, receipt_text)
    print(receipt_text)


if __name__ == "__main__":
    main()
