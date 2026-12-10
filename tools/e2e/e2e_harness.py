#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Ephemeral test-only Docker harness layered on top of `ovpt/unleash-runtime:local`.

The production/local runtime image (`ovpt/unleash-runtime:local`, built from
`deploy/k8s/Dockerfile`) intentionally omits `git` and `python3` to minimize CVE
surface (`0 Critical / 0 High fixable` on Debian 13 Trixie).

Local E2E suites that need `python3` (loopback 302 redirect/SQLite chaos probes)
or `git` (`unleash dev seed`) layer those test-only packages in an ephemeral
image strictly for the duration of the test run and unconditionally remove it in
`finally:`, leaving `ovpt/unleash-runtime:local` untouched and zero stray images
on the host.
"""

from __future__ import annotations

import contextlib
import os
import secrets
import subprocess
import tempfile
from pathlib import Path
from typing import Iterator

RUNTIME_IMAGE = "ovpt/unleash-runtime:local"
FORBIDDEN_BASE_IMAGE_TOKENS = ("nativegui", "webkit2gtk")


def assert_allowed_runtime_image(image: str) -> None:
    lowered = image.lower()
    for token in FORBIDDEN_BASE_IMAGE_TOKENS:
        if token in lowered:
            raise SystemExit(
                f"Refus fail-closed : l'image runtime {image!r} contient le jeton interdit {token!r}."
            )


@contextlib.contextmanager
def ephemeral_e2e_harness_image(
    runtime_image: str = RUNTIME_IMAGE,
    *,
    need_python: bool = False,
    need_git: bool = False,
) -> Iterator[str]:
    """Yield an image tag with the requested test-only tools layered on `runtime_image`.

    Removes the temporary image unconditionally on exit.
    """
    assert_allowed_runtime_image(runtime_image)
    packages: list[str] = []
    if need_python:
        packages.append("python3")
    if need_git:
        packages.append("git")
    if not packages:
        yield runtime_image
        return

    tag = f"ovpt/unleash-e2e-harness:ephemeral-{os.getpid()}-{secrets.token_hex(4)}"
    pkg_list = " ".join(packages)
    dockerfile = (
        f"FROM {runtime_image}\n"
        "USER 0:0\n"
        "RUN DEBIAN_FRONTEND=noninteractive apt-get update \\\n"
        f" && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends {pkg_list} \\\n"
        " && rm -rf /var/lib/apt/lists/*\n"
        "USER 1000:1000\n"
    )
    built = False
    try:
        with tempfile.TemporaryDirectory(prefix="unleash-e2e-harness.") as tmp:
            (Path(tmp) / "Dockerfile").write_text(dockerfile, encoding="utf-8")
            subprocess.run(
                [
                    "docker",
                    "buildx",
                    "build",
                    "--provenance=false",
                    "--sbom=false",
                    "--load",
                    "-t",
                    tag,
                    tmp,
                ],
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            built = True
        yield tag
    finally:
        if built:
            subprocess.run(
                ["docker", "rmi", "-f", tag],
                check=False,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
