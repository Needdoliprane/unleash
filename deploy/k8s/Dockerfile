# SPDX-License-Identifier: Apache-2.0
# Multi-stage immutable distroless runtime image for OVPT Unleash (`unleashd` + `unleash-web` + execution helpers).
# M299 Lot B2:
# - Runtime base: `gcr.io/distroless/cc-debian13:nonroot` (Debian 13 Trixie glibc 2.41, 0C/0H fixable, ZERO sh/bash/curl/wget/nc/apt/apk/python3/psql).
# - Rust builder: `rust:1.94.1-trixie` (Debian 13 Trixie glibc 2.41 ABI match — never mismatch builder/runtime glibc ABI).
# - UID/GID 1000:1000 preserved with minimal `/etc/passwd` & `/etc/group` for QA NFSv4.1 PVC ownership parity (truenas-nfs-qa).
# - Complies with Kubernetes PodSecurity `restricted`, `readOnlyRootFilesystem: true`, INV-032 (UDS 0600 only),
#   INV-046 (no `.claude/` copied), and INV-052 (zero secrets).
# Supports both native linux/amd64 builds (GitHub Actions) and native-host cross-compilation from Apple Silicon.

FROM --platform=$BUILDPLATFORM node:22-trixie-slim@sha256:8aab0e10f343ab58893adc2250a47ec2bd1d3bf0d255e2d971a3045abbaea4e1 AS gui-builder
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
WORKDIR /src/apps/gui-renderer
RUN corepack enable
COPY apps/gui-renderer/package.json apps/gui-renderer/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY apps/gui-renderer ./
RUN pnpm run build \
    && find /src/apps/gui-renderer/dist -type d -exec chmod 0755 {} + \
    && find /src/apps/gui-renderer/dist -type f -exec chmod 0644 {} +

FROM --platform=$BUILDPLATFORM rust:1.94.1-trixie@sha256:652612f07bfbbdfa3af34761c1e435094c00dde4a98036132fca28c7bb2b165c AS rust-builder
ARG BUILDARCH
ARG TARGETARCH
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config \
    && if [ "${BUILDARCH:-}" != "${TARGETARCH:-}" ] && [ "${TARGETARCH:-}" = "amd64" ]; then \
         apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu g++-x86-64-linux-gnu; \
       elif [ "${BUILDARCH:-}" != "${TARGETARCH:-}" ] && [ "${TARGETARCH:-}" = "arm64" ]; then \
         apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu g++-aarch64-linux-gnu; \
       fi \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
# Compile-time JSON schema embedded via include_str! in unleash-store (never copied into runtime stage; INV-046).
COPY .claude/schemas/skill.schema.json .claude/schemas/skill.schema.json
COPY crates crates
COPY --from=gui-builder /src/apps/gui-renderer/dist apps/gui-renderer/dist
ARG VCS_REF=""
RUN set -eu; \
    install -d -m 0755 /out /out/etc; \
    if printf '%s' "${VCS_REF:-}" | grep -Eq '^[0-9a-f]{40}$'; then \
      export UNLEASH_GIT_REVISION="${VCS_REF}"; \
    fi; \
    if [ "${BUILDARCH:-}" = "${TARGETARCH:-}" ]; then \
      cargo build --release --locked \
        --bin unleash \
        --bin unleashd \
        --bin unleash-process-host \
        --bin unleash-agent-worker; \
      OUT_DIR="target/release"; \
    elif [ "${TARGETARCH:-}" = "amd64" ]; then \
      rustup target add x86_64-unknown-linux-gnu; \
      CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
      CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++ \
      AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
      cargo build --release --locked --target x86_64-unknown-linux-gnu \
        --bin unleash \
        --bin unleashd \
        --bin unleash-process-host \
        --bin unleash-agent-worker; \
      OUT_DIR="target/x86_64-unknown-linux-gnu/release"; \
    elif [ "${TARGETARCH:-}" = "arm64" ]; then \
      rustup target add aarch64-unknown-linux-gnu; \
      CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
      CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++ \
      AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
      cargo build --release --locked --target aarch64-unknown-linux-gnu \
        --bin unleash \
        --bin unleashd \
        --bin unleash-process-host \
        --bin unleash-agent-worker; \
      OUT_DIR="target/aarch64-unknown-linux-gnu/release"; \
    else \
      echo "Unsupported TARGETARCH=${TARGETARCH:-<empty>}" >&2; \
      exit 1; \
    fi; \
    install -m 0755 \
      "${OUT_DIR}/unleashd" \
      "${OUT_DIR}/unleash" \
      "${OUT_DIR}/unleash-process-host" \
      "${OUT_DIR}/unleash-agent-worker" \
      /out/; \
    printf '%s\n' \
      'root:x:0:0:root:/root:/sbin/nologin' \
      'unleash:x:1000:1000:OVPT Unleash:/var/lib/unleash/home:/sbin/nologin' \
      'nonroot:x:65532:65532:nonroot:/home/nonroot:/sbin/nologin' \
      'nobody:x:65534:65534:nobody:/nonexistent:/sbin/nologin' \
      > /out/etc/passwd; \
    printf '%s\n' \
      'root:x:0:' \
      'tty:x:5:' \
      'staff:x:50:' \
      'unleash:x:1000:' \
      'nonroot:x:65532:' \
      'nobody:x:65534:' \
      > /out/etc/group; \
    chmod 0644 /out/etc/passwd /out/etc/group

# Hardened Distroless Debian 13 (cc-debian13:nonroot) runtime — ZERO shell, package manager, or scripting runtime.
# Includes glibc 2.41, libgcc_s, libstdc++, and `/etc/ssl/certs/ca-certificates.crt` (`SSL_CERT_FILE` pre-set).
# Optional host-local Git IPCs return typed errors cleanly without a host `git` binary.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd AS runtime
ARG VCS_REF="unknown"
ARG IMAGE_VERSION="dev"
ARG BUILD_DATE=""
LABEL org.opencontainers.image.title="OVPT Unleash Runtime" \
      org.opencontainers.image.description="OVPT Unleash — Open-source AI agent host (linux/amd64, distroless cc-debian13)" \
      org.opencontainers.image.source="https://github.com/ovpt-production/unleash" \
      org.opencontainers.image.revision="${VCS_REF}" \
      org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.created="${BUILD_DATE}" \
      org.opencontainers.image.licenses="Apache-2.0"

COPY --from=rust-builder --chown=0:0 /out/etc/passwd /etc/passwd
COPY --from=rust-builder --chown=0:0 /out/etc/group /etc/group
COPY --from=rust-builder --chown=0:0 /out/unleashd /usr/local/bin/unleashd
COPY --from=rust-builder --chown=0:0 /out/unleash /usr/local/bin/unleash
COPY --from=rust-builder --chown=0:0 /out/unleash-process-host /usr/local/bin/unleash-process-host
COPY --from=rust-builder --chown=0:0 /out/unleash-agent-worker /usr/local/bin/unleash-agent-worker
COPY --from=gui-builder --chown=0:0 /src/apps/gui-renderer/dist /usr/share/unleash-web/dist

USER 1000:1000
WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/unleash"]
CMD ["auto-entrypoint"]
