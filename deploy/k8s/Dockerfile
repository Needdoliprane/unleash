# SPDX-License-Identifier: Apache-2.0
# Multi-stage immutable runtime image for OVPT Unleash (`unleashd` + `unleash-web` + execution helpers).
# Complies with Kubernetes PodSecurity `restricted` (UID/GID 1000, readOnlyRootFilesystem-ready),
# INV-032 (unleashd Unix socket 0600 only, no TCP port), INV-046 (no `.claude/` copied), and INV-052 (zero secrets).

FROM node:22-bookworm-slim AS gui-builder
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
WORKDIR /src/apps/gui-renderer
RUN corepack enable
COPY apps/gui-renderer/package.json apps/gui-renderer/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY apps/gui-renderer ./
RUN pnpm run build

FROM rust:1.94.1-bookworm AS rust-builder
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
# Compile-time JSON schema embedded via include_str! in unleash-store (never copied into runtime stage; INV-046).
COPY .claude/schemas/skill.schema.json .claude/schemas/skill.schema.json
COPY crates crates
COPY --from=gui-builder /src/apps/gui-renderer/dist apps/gui-renderer/dist
RUN cargo build --release --locked \
      --bin unleash \
      --bin unleashd \
      --bin unleash-process-host \
      --bin unleash-agent-worker

FROM debian:bookworm-slim AS runtime
LABEL org.opencontainers.image.title="OVPT Unleash Runtime" \
      org.opencontainers.image.description="OVPT Unleash daemon (unleashd), remote Web BFF (unleash-web) and local execution binaries" \
      org.opencontainers.image.source="https://github.com/Needdoliprane/unleash" \
      org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 unleash \
    && useradd -m -u 1000 -g 1000 -s /usr/sbin/nologin unleash \
    && install -d -m 0755 /usr/local/bin /usr/share/unleash-web

COPY --from=rust-builder /src/target/release/unleashd /usr/local/bin/unleashd
COPY --from=rust-builder /src/target/release/unleash /usr/local/bin/unleash
COPY --from=rust-builder /src/target/release/unleash-process-host /usr/local/bin/unleash-process-host
COPY --from=rust-builder /src/target/release/unleash-agent-worker /usr/local/bin/unleash-agent-worker
COPY --from=gui-builder /src/apps/gui-renderer/dist /usr/share/unleash-web/dist

RUN chmod 0755 \
      /usr/local/bin/unleashd \
      /usr/local/bin/unleash \
      /usr/local/bin/unleash-process-host \
      /usr/local/bin/unleash-agent-worker \
    && chmod -R a+rX /usr/share/unleash-web/dist

USER 1000:1000
WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/unleash"]
CMD ["--help"]
