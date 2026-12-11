#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Compilation des binaires Rust et du renderer GUI React/TypeScript (`make build`).

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$SCRIPT_DIR/common.sh"

MODE="${1:-all}"

build_binaries() {
    cargo_flags=""
    if [ "$PROFILE" = "release" ]; then
        cargo_flags="--release"
    elif [ "$PROFILE" != "debug" ]; then
        echo "[build] Erreur : PROFILE invalide '$PROFILE' (attendu : debug ou release)." >&2
        exit 2
    fi
    echo "[build] Compilation des 4 binaires Unleash (PROFILE=$PROFILE, CARGO_TARGET_DIR=$EFFECTIVE_TARGET_DIR)..."
    # shellcheck disable=SC2086
    cargo build --manifest-path "$REPO_ROOT/Cargo.toml" --locked $cargo_flags \
        -p unleash-daemon --bin unleashd \
        -p unleash-cli --bin unleash \
        -p unleash-process-host --bin unleash-process-host \
        -p unleash-agent-worker --bin unleash-agent-worker
    echo "[build] Binaires prêts dans $BIN_DIR"
}

build_gui() {
    src_gui="$REPO_ROOT/apps/gui-renderer"
    if [ ! -f "$src_gui/package.json" ]; then
        echo "[build] Erreur : $src_gui/package.json introuvable." >&2
        exit 1
    fi

    if [ -n "${UNLEASH_HOST_GUI_WORK_DIR:-}" ]; then
        work_gui="$UNLEASH_HOST_GUI_WORK_DIR/apps/gui-renderer"
        echo "[build] Compilation GUI hors dépôt dans le cache local configuré par tools/bench/env.sh..."
        mkdir -p "$work_gui"
        rsync -a --delete \
            --exclude node_modules \
            --exclude dist \
            --exclude test-results \
            --exclude playwright-report \
            "$src_gui/" "$work_gui/"
        if [ ! -d "$work_gui/node_modules" ] || [ "$work_gui/pnpm-lock.yaml" -nt "$work_gui/node_modules/.modules.yaml" ]; then
            pnpm --dir "$work_gui" install --frozen-lockfile
        fi
        pnpm --dir "$work_gui" build
        mkdir -p "$DIST_DIR"
        rsync -a --delete "$work_gui/dist/" "$DIST_DIR/"
    else
        echo "[build] Compilation GUI dans $src_gui..."
        if [ ! -d "$src_gui/node_modules" ]; then
            pnpm --dir "$src_gui" install --frozen-lockfile
        fi
        pnpm --dir "$src_gui" build
    fi
    echo "[build] Assets GUI prêts dans $DIST_DIR"
}

case "$MODE" in
    all)
        build_binaries
        build_gui
        ;;
    binaries)
        build_binaries
        ;;
    gui)
        build_gui
        ;;
    *)
        echo "Usage: $0 [all|binaries|gui]" >&2
        exit 2
        ;;
esac
