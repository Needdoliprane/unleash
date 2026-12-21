# SPDX-License-Identifier: Apache-2.0
# Multi-stage immutable runtime image for OVPT Unleash (`unleashd` + `unleash-web` + execution helpers).
# Complies with Kubernetes PodSecurity `restricted` (UID/GID 1000, readOnlyRootFilesystem-ready),
# INV-032 (unleashd Unix socket 0600 only, no TCP port), INV-046 (no `.claude/` copied), and INV-052 (zero secrets).
# Supports both native linux/amd64 builds (GitHub Actions) and native-host cross-compilation from Apple Silicon.

FROM --platform=$BUILDPLATFORM node:22-trixie-slim@sha256:8aab0e10f343ab58893adc2250a47ec2bd1d3bf0d255e2d971a3045abbaea4e1 AS gui-builder
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
WORKDIR /src/apps/gui-renderer
RUN corepack enable
COPY apps/gui-renderer/package.json apps/gui-renderer/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY apps/gui-renderer ./
RUN pnpm run build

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
    install -d /out; \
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
    cp "${OUT_DIR}/unleashd" \
       "${OUT_DIR}/unleash" \
       "${OUT_DIR}/unleash-process-host" \
       "${OUT_DIR}/unleash-agent-worker" \
       /out/

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime
ARG VCS_REF="unknown"
ARG IMAGE_VERSION="dev"
ARG BUILD_DATE=""
LABEL org.opencontainers.image.title="OVPT Unleash Runtime" \
      org.opencontainers.image.description="OVPT Unleash — Open-source AI agent host (linux/amd64)" \
      org.opencontainers.image.source="https://github.com/ovpt-production/unleash" \
      org.opencontainers.image.revision="${VCS_REF}" \
      org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.created="${BUILD_DATE}" \
      org.opencontainers.image.licenses="Apache-2.0"

# Hardened Debian 13 (Trixie) minimal runtime:
# - `apt-get upgrade -y` applies latest security patches (glibc, openssl) on top of pinned base digest.
# - `git` is intentionally omitted from the K8s runtime (no local Git workspaces mounted in K8s pods;
#   eliminates git, expat, krb5, libcurl, and transitive Perl packages). Optional host-local Git IPCs
#   return typed errors cleanly if invoked without a host `git` binary.
ARG DEBIAN_SEC_EPOCH=20261217-cve-2026-150246
ARG CVE_BASE_REFRESH=0
RUN : "${DEBIAN_SEC_EPOCH}" "${CVE_BASE_REFRESH}" \
    && apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 unleash \
    && useradd -m -u 1000 -g 1000 -s /usr/sbin/nologin unleash \
    && install -d -m 0755 /usr/local/bin /usr/share/unleash-web

COPY --from=rust-builder /out/unleashd /usr/local/bin/unleashd
COPY --from=rust-builder /out/unleash /usr/local/bin/unleash
COPY --from=rust-builder /out/unleash-process-host /usr/local/bin/unleash-process-host
COPY --from=rust-builder /out/unleash-agent-worker /usr/local/bin/unleash-agent-worker
COPY --from=gui-builder /src/apps/gui-renderer/dist /usr/share/unleash-web/dist

RUN chmod 0755 \
      /usr/local/bin/unleashd \
      /usr/local/bin/unleash \
      /usr/local/bin/unleash-process-host \
      /usr/local/bin/unleash-agent-worker \
    && find /usr/share/unleash-web/dist -type d -exec chmod 0755 {} + \
    && find /usr/share/unleash-web/dist -type f -exec chmod 0644 {} +

USER 1000:1000
WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/unleash"]
CMD ["auto-entrypoint"]
