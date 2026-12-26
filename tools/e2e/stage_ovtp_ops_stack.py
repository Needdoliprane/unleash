#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Prepare the reproducible local Unleash Docker stack connected to ovtp-ops.

- Builds `ovpt/unleash-runtime:local` from the hardened multi-stage
  `deploy/k8s/Dockerfile` (default `--build-mode k8s-dockerfile`, Distroless
  Debian 13 `gcr.io/distroless/cc-debian13:nonroot` pinned by digest, non-root
  uid/gid 1000, zero secrets baked in, zero shell/`git`/WebKit2GTK) or from
  pre-built Linux ARM64 binaries in the shared Docker bench (`--build-mode
  bench`) onto the same hardened Distroless Debian 13 (`cc-debian13:nonroot`)
  base. Never uses `unleash-qualif-v1-nativegui` as a runtime base.
- Stages strict POSIX Docker volumes (`0400` secrets, `0700` rendezvous/data,
  zero SMB bind-mounts in runtime containers).
- Validates `docker compose config --quiet` and native `nginx -t`.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

PROJECT_NAME = "unleash-ovtp-ops"
BENCH_CONTAINER = os.environ.get("UNLEASH_DOCKER_BENCH", "unleash-bench-m4b-20261125")
# Pinned Distroless Debian 13 (cc-debian13:nonroot) multi-arch digest shared with deploy/k8s/Dockerfile (M299 Lot B2).
# Strictly forbids GUI/WebKit2GTK test images (e.g. unleash-qualif-v1-nativegui).
RUNTIME_BASE_IMAGE = (
    "gcr.io/distroless/cc-debian13:nonroot@sha256:"
    "147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd"
)
FORBIDDEN_BASE_IMAGE_TOKENS = ("nativegui", "webkit2gtk")
RUNTIME_IMAGE = "ovpt/unleash-runtime:local"
NGINX_IMAGE = (
    "nginx:stable-alpine@sha256:"
    "caf4e1e032a20f9c3c5e28fc7f25ffd768ad8677b4975c54193075997b3a97e3"
)
DEFAULT_OVTP_OPS_ROOT = Path("/Volumes/personal_folder/ovtp-ops")
SSD_GUI_DIST_CANDIDATES = (
    Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/dist"),
    Path("/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer/dist"),
)


def resolve_dist_dir(explicit: Path | None, repo: Path) -> Path:
    if explicit is not None:
        return explicit
    candidates = [repo / "apps" / "gui-renderer" / "dist", *SSD_GUI_DIST_CANDIDATES]
    for candidate in candidates:
        if (candidate / "index.html").is_file():
            return candidate
    return candidates[0]


def run(cmd: list[str], *, input_bytes: bytes | None = None, capture: bool = False) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd,
        input=input_bytes,
        check=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
    )


def ensure_volume(name: str) -> None:
    run(["docker", "volume", "create", name], capture=True)


def stage_volume_files(
    volume: str,
    files: dict[str, tuple[bytes, int]],
    *,
    uid: int,
    gid: int,
    dir_mode: int = 0o755,
    subdirs: list[tuple[str, int]] | None = None,
) -> None:
    ensure_volume(volume)
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        for rel, (data, mode) in files.items():
            info = tarfile.TarInfo(name=rel)
            info.size = len(data)
            info.mode = mode
            info.uid = uid
            info.gid = gid
            info.mtime = 0
            tf.addfile(info, io.BytesIO(data))
    script_lines = [
        "set -eu",
        "rm -rf /target/* /target/.[!.]* /target/..?* 2>/dev/null || true",
        "tar -xf - -C /target",
        f"chown -R {uid}:{gid} /target",
        f"chmod {dir_mode:04o} /target",
    ]
    for rel, mode in subdirs or []:
        script_lines.append(f"mkdir -p /target/{rel}")
        script_lines.append(f"chown {uid}:{gid} /target/{rel}")
        script_lines.append(f"chmod u=rwx,go=,u-s,g-s,o-t /target/{rel}" if mode == 0o700 else f"chmod {mode:04o} /target/{rel}")
    for rel, (_, mode) in files.items():
        script_lines.append(f"chmod {mode:04o} /target/{rel}")
    run(
        [
            "docker",
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "-v",
            f"{volume}:/target",
            "--user",
            "0:0",
            "--entrypoint",
            "/bin/sh",
            NGINX_IMAGE,
            "-c",
            "\n".join(script_lines),
        ],
        input_bytes=buf.getvalue(),
    )


def _assert_allowed_base_image(image: str) -> None:
    lowered = image.lower()
    for token in FORBIDDEN_BASE_IMAGE_TOKENS:
        if token in lowered:
            raise SystemExit(
                f"Refus fail-closed : l'image de base {image!r} contient le jeton interdit "
                f"{token!r}. Utiliser deploy/k8s/Dockerfile (gcr.io/distroless/cc-debian13:nonroot)."
            )


def _assert_allowed_dockerfile(dockerfile_text: str) -> None:
    for raw_line in dockerfile_text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        upper = line.upper()
        if upper.startswith("FROM ") or upper.startswith("ARG "):
            _assert_allowed_base_image(line)


def _git_head_sha(repo: Path) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), "rev-parse", "HEAD"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    if proc.returncode == 0 and proc.stdout.strip():
        return proc.stdout.strip()
    return "unknown"


def build_runtime_image_from_k8s_dockerfile(repo: Path) -> None:
    dockerfile = repo / "deploy" / "k8s" / "Dockerfile"
    if not dockerfile.is_file():
        raise SystemExit(f"Dockerfile K8s introuvable : {dockerfile}")
    dockerfile_text = dockerfile.read_text(encoding="utf-8")
    _assert_allowed_dockerfile(dockerfile_text)
    vcs_ref = _git_head_sha(repo)
    image_version = f"local-{vcs_ref[:8]}" if vcs_ref != "unknown" else "local"
    build_date = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    run(
        [
            "docker",
            "buildx",
            "build",
            "--provenance=mode=max",
            "-f",
            str(dockerfile),
            "--build-arg",
            f"VCS_REF={vcs_ref}",
            "--build-arg",
            f"IMAGE_VERSION={image_version}",
            "--build-arg",
            f"BUILD_DATE={build_date}",
            "-t",
            RUNTIME_IMAGE,
            "--load",
            str(repo),
        ]
    )


def build_runtime_image_from_bench(dist_dir: Path, profile: str = "debug") -> None:
    _assert_allowed_base_image(RUNTIME_BASE_IMAGE)
    if not (dist_dir / "index.html").is_file():
        raise SystemExit(f"dist_dir introuvable ou incomplet : {dist_dir}")
    if profile not in ("debug", "release"):
        raise SystemExit(f"profil Cargo invalide : {profile!r} (attendu 'debug' ou 'release')")

    with tempfile.TemporaryDirectory(prefix="unleash-runtime-ctx.") as tmp:
        ctx = Path(tmp)
        bins_dir = ctx / "bin"
        bins_dir.mkdir(parents=True)
        for binary in ("unleashd", "unleash", "unleash-process-host", "unleash-agent-worker"):
            run(
                [
                    "docker",
                    "cp",
                    f"{BENCH_CONTAINER}:/cargo-target/shared/{profile}/{binary}",
                    str(bins_dir / binary),
                ]
            )
            (bins_dir / binary).chmod(0o755)

        shutil.copytree(dist_dir, ctx / "dist")
        for root_dir, sub_dirs, sub_files in os.walk(ctx / "dist"):
            Path(root_dir).chmod(0o755)
            for dname in sub_dirs:
                (Path(root_dir) / dname).chmod(0o755)
            for fname in sub_files:
                (Path(root_dir) / fname).chmod(0o644)
        etc_dir = ctx / "etc"
        etc_dir.mkdir(parents=True)
        (etc_dir / "passwd").write_text(
            "root:x:0:0:root:/root:/sbin/nologin\n"
            "unleash:x:1000:1000:OVPT Unleash:/var/lib/unleash/home:/sbin/nologin\n"
            "nonroot:x:65532:65532:nonroot:/home/nonroot:/sbin/nologin\n"
            "nobody:x:65534:65534:nobody:/nonexistent:/sbin/nologin\n",
            encoding="utf-8",
        )
        (etc_dir / "group").write_text(
            "root:x:0:\n"
            "tty:x:5:\n"
            "staff:x:50:\n"
            "unleash:x:1000:\n"
            "nonroot:x:65532:\n"
            "nobody:x:65534:\n",
            encoding="utf-8",
        )
        (etc_dir / "passwd").chmod(0o644)
        (etc_dir / "group").chmod(0o644)
        (ctx / "Dockerfile").write_text(
            f"""FROM {RUNTIME_BASE_IMAGE}
COPY --chown=0:0 etc/passwd /etc/passwd
COPY --chown=0:0 etc/group /etc/group
COPY --chown=0:0 bin/unleashd /usr/local/bin/unleashd
COPY --chown=0:0 bin/unleash /usr/local/bin/unleash
COPY --chown=0:0 bin/unleash-process-host /usr/local/bin/unleash-process-host
COPY --chown=0:0 bin/unleash-agent-worker /usr/local/bin/unleash-agent-worker
COPY --chown=0:0 dist /usr/share/unleash-web/dist
USER 1000:1000
WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/unleash"]
CMD ["--help"]
""",
            encoding="utf-8",
        )
        run(
            [
                "docker",
                "buildx",
                "build",
                "--provenance=mode=max",
                "-t",
                RUNTIME_IMAGE,
                "--load",
                str(ctx),
            ]
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--ovtp-ops", type=Path, default=DEFAULT_OVTP_OPS_ROOT)
    parser.add_argument("--dist-dir", type=Path, default=None)
    parser.add_argument(
        "--build-mode",
        choices=("k8s-dockerfile", "bench"),
        default="k8s-dockerfile",
        help="Image build source: 'k8s-dockerfile' (default, deploy/k8s/Dockerfile) or 'bench' (Distroless Debian 13 cc-debian13:nonroot + binaries from shared Docker bench).",
    )
    parser.add_argument("--profile", choices=("debug", "release"), default="debug")
    parser.add_argument("--export-proxy-cert", type=Path, default=None)
    parser.add_argument("--skip-image-build", action="store_true")
    args = parser.parse_args()

    repo = args.repo_root.resolve()
    secret_src = args.ovtp_ops / ".state" / "clients" / "unleash" / "unleash_oidc_client_secret"
    if not secret_src.is_file():
        raise SystemExit(f"Secret client OIDC introuvable : {secret_src}")

    if not args.skip_image_build:
        if args.build_mode == "k8s-dockerfile":
            print(f"[stage] Building {RUNTIME_IMAGE} from {repo / 'deploy' / 'k8s' / 'Dockerfile'} ...")
            build_runtime_image_from_k8s_dockerfile(repo)
        else:
            dist_dir = resolve_dist_dir(args.dist_dir, repo)
            print(
                f"[stage] Building {RUNTIME_IMAGE} from {RUNTIME_BASE_IMAGE} + "
                f"{BENCH_CONTAINER}:/cargo-target/shared/{args.profile} + dist_dir={dist_dir} ..."
            )
            build_runtime_image_from_bench(dist_dir, profile=args.profile)

    # 1. Stage empty data & private rendezvous volumes (0700, uid 1000, zero S_ISGID)
    stage_volume_files(
        f"{PROJECT_NAME}_unleash_data",
        {},
        uid=1000,
        gid=1000,
        dir_mode=0o700,
        subdirs=[("data", 0o700), ("home", 0o700), ("config", 0o700), ("state", 0o700)],
    )
    stage_volume_files(
        f"{PROJECT_NAME}_unleash_rdv",
        {},
        uid=1000,
        gid=1000,
        dir_mode=0o700,
        subdirs=[("rdv", 0o700)],
    )

    # 2. Stage unleash-web TOML config & 0400 OIDC client secret (never printed)
    toml_bytes = (repo / "deploy" / "web" / "unleash-web.ovtp-ops.example.toml").read_bytes()
    secret_bytes = secret_src.read_bytes().strip()
    stage_volume_files(
        f"{PROJECT_NAME}_unleash_web_config",
        {"unleash-web.toml": (toml_bytes, 0o444)},
        uid=1000,
        gid=1000,
        dir_mode=0o755,
    )
    stage_volume_files(
        f"{PROJECT_NAME}_unleash_web_secrets",
        {"unleash_oidc_client_secret": (secret_bytes, 0o400)},
        uid=1000,
        gid=1000,
        dir_mode=0o700,
    )

    # 3. Generate local TLS leaf cert for https://unleash.ovpt.localhost:17432 and stage Nginx config
    nginx_bytes = (repo / "deploy" / "web" / "nginx-ovtp-ops.conf").read_bytes()
    with tempfile.TemporaryDirectory(prefix="unleash-proxy-tls.") as tmp:
        key_path = Path(tmp) / "tls.key"
        crt_path = Path(tmp) / "tls.crt"
        run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "7",
                "-keyout",
                str(key_path),
                "-out",
                str(crt_path),
                "-subj",
                "/CN=unleash.ovpt.localhost",
                "-addext",
                "subjectAltName=DNS:unleash.ovpt.localhost,DNS:unleash-a.ovpt.localhost,DNS:unleash-b.ovpt.localhost,DNS:localhost,IP:127.0.0.1",
            ],
            capture=True,
        )
        crt_bytes = crt_path.read_bytes()
        key_bytes = key_path.read_bytes()
        if args.export_proxy_cert is not None:
            args.export_proxy_cert.parent.mkdir(parents=True, exist_ok=True)
            args.export_proxy_cert.write_bytes(crt_bytes)
            args.export_proxy_cert.chmod(0o644)
        fp = hashlib.sha256(crt_bytes).hexdigest()[:16]
        print(f"[stage] Staged proxy TLS leaf cert for unleash.ovpt.localhost (sha256={fp}...)")

    stage_volume_files(
        f"{PROJECT_NAME}_unleash_proxy_config",
        {"unleash-ovtp-ops.conf": (nginx_bytes, 0o444)},
        uid=101,
        gid=101,
        dir_mode=0o755,
    )
    stage_volume_files(
        f"{PROJECT_NAME}_unleash_proxy_tls",
        {"tls.crt": (crt_bytes, 0o444), "tls.key": (key_bytes, 0o400)},
        uid=101,
        gid=101,
        dir_mode=0o700,
    )

    # 4. Validate compose YAML & native `nginx -t` inside nginx:stable-alpine
    compose_file = repo / "deploy" / "web" / "compose.ovtp-ops.yaml"
    run(["docker", "compose", "-f", str(compose_file), "config", "--quiet"])
    print("[stage] docker compose config --quiet: OK")

    # Validate nginx syntax offline by stubbing upstream host via --add-host
    run(
        [
            "docker",
            "run",
            "--rm",
            "--network",
            "none",
            "--add-host",
            "unleash-web:127.0.0.1",
            "--user",
            "101:101",
            "--read-only",
            "--tmpfs",
            "/tmp:size=16m,mode=1777",
            "-v",
            f"{PROJECT_NAME}_unleash_proxy_config:/etc/nginx/unleash:ro",
            "-v",
            f"{PROJECT_NAME}_unleash_proxy_tls:/etc/nginx/tls:ro",
            NGINX_IMAGE,
            "nginx",
            "-t",
            "-c",
            "/etc/nginx/unleash/unleash-ovtp-ops.conf",
        ]
    )
    print("[stage] native nginx -t inside nginx:stable-alpine: OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
