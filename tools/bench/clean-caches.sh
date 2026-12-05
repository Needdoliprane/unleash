#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Inspection et nettoyage borné des caches de build Unleash (hôte + banc Docker partagé).
# Ne touche jamais aux dépôts partenaires, ni aux conteneurs actifs, ni aux rapports .md/captures.
#
# Usage :
#   sh tools/bench/clean-caches.sh [--status | --dry-run | --apply] [--include-shared-target]
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
# shellcheck source=tools/bench/env.sh
. "$here/env.sh"

mode=status
include_shared=false

for arg in "$@"; do
    case "$arg" in
        --status) mode=status ;;
        --dry-run) mode=dry-run ;;
        --apply) mode=apply ;;
        --include-shared-target) include_shared=true ;;
        -h|--help)
            sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            printf 'Argument inconnu : %s\n' "$arg" >&2
            exit 2
            ;;
    esac
done

show_size() {
    label=$1
    path=$2
    if [ -e "$path" ]; then
        size=$(du -sh "$path" 2>/dev/null | awk '{print $1}')
        printf '  %-36s %8s  (%s)\n' "$label" "$size" "$path"
    else
        printf '  %-36s %8s  (%s)\n' "$label" "absent" "$path"
    fi
}

printf '=== Caches unifiés Unleash (hôte) ===\n'
show_size "CARGO_TARGET_DIR (hôte)" "$UNLEASH_HOST_CARGO_TARGET_DIR"
show_size "GUI renderer SSD (réutilisable)" "$UNLEASH_HOST_GUI_WORK_DIR"
show_size "pnpm store partagé" "$UNLEASH_HOST_PNPM_STORE"
if [ -d "$HOME/audits" ]; then
    show_size "Dossier audits (~ /audits)" "$HOME/audits"
fi

if command -v docker >/dev/null 2>&1 && docker inspect "$UNLEASH_DOCKER_BENCH" >/dev/null 2>&1; then
    printf '\n=== Banc Docker partagé (%s) ===\n' "$UNLEASH_DOCKER_BENCH"
    docker exec "$UNLEASH_DOCKER_BENCH" sh -c '
        for p in /cargo-home /cargo-target /work /opt/pnpm-store; do
            if [ -e "$p" ]; then
                printf "  %-24s %s\n" "$p" "$(du -sh "$p" 2>/dev/null | awk "{print \$1}")"
            fi
        done
        echo "  Entrées /cargo-target :"
        ls -1 /cargo-target 2>/dev/null | sed "s/^/    - /" || true
        echo "  Entrées /work :"
        ls -1 /work 2>/dev/null | sed "s/^/    - /" || true
    '
    exited_qa=$(docker ps -a --filter "status=exited" --filter "name=unleash-qa-" --format '{{.Names}}' 2>/dev/null || true)
    if [ -n "$exited_qa" ]; then
        printf '  Conteneurs QA Unleash arrêtés :\n'
        printf '%s\n' "$exited_qa" | sed 's/^/    - /'
    else
        printf '  Conteneurs QA Unleash arrêtés : aucun\n'
    fi
fi

[ "$mode" = status ] && exit 0

printf '\n=== Action (%s) ===\n' "$mode"

# 1. Conteneurs QA Unleash arrêtés (jamais les conteneurs actifs ni les partenaires)
if command -v docker >/dev/null 2>&1; then
    exited_qa=$(docker ps -a --filter "status=exited" --filter "name=unleash-qa-" --format '{{.Names}}' 2>/dev/null || true)
    for cname in $exited_qa; do
        if [ "$mode" = apply ]; then
            printf '  Suppression conteneur arrêté : %s\n' "$cname"
            docker rm "$cname" >/dev/null
        else
            printf '  [dry-run] docker rm %s\n' "$cname"
        fi
    done

    # 2. Cibles dupliquées dans /cargo-target/* (hors /cargo-target/shared) dans le banc Docker
    if docker inspect "$UNLEASH_DOCKER_BENCH" >/dev/null 2>&1; then
        if docker top "$UNLEASH_DOCKER_BENCH" -eo comm 2>/dev/null | grep -Eq '^(cargo|rustc|clippy-driver|rustdoc)$'; then
            printf '  Banc Docker actif (compilation en cours) : nettoyage /cargo-target ignoré par sécurité.\n' >&2
            exit 1
        fi
        extras=$(docker exec "$UNLEASH_DOCKER_BENCH" sh -c '
            for d in /cargo-target/*; do
                [ -e "$d" ] || continue
                [ "$d" = "/cargo-target/shared" ] && continue
                printf "%s\n" "$d"
            done
        ' 2>/dev/null || true)
        for d in $extras; do
            if [ "$mode" = apply ]; then
                printf '  Suppression cible Docker non unifiée : %s\n' "$d"
                docker exec "$UNLEASH_DOCKER_BENCH" rm -rf -- "$d"
            else
                printf '  [dry-run] docker exec %s rm -rf -- %s\n' "$UNLEASH_DOCKER_BENCH" "$d"
            fi
        done
        if [ "$include_shared" = true ]; then
            if [ "$mode" = apply ]; then
                printf '  Purge cible Docker partagée : %s\n' "$UNLEASH_DOCKER_TARGET_DIR"
                docker exec "$UNLEASH_DOCKER_BENCH" rm -rf -- "$UNLEASH_DOCKER_TARGET_DIR"
            else
                printf '  [dry-run] docker exec %s rm -rf -- %s\n' "$UNLEASH_DOCKER_BENCH" "$UNLEASH_DOCKER_TARGET_DIR"
            fi
        fi
    fi
fi

# 3. Cible hôte partagée uniquement sur demande explicite
if [ "$include_shared" = true ] && [ -e "$UNLEASH_HOST_CARGO_TARGET_DIR" ]; then
    if [ "$mode" = apply ]; then
        printf '  Purge cible hôte partagée : %s\n' "$UNLEASH_HOST_CARGO_TARGET_DIR"
        rm -rf -- "$UNLEASH_HOST_CARGO_TARGET_DIR"
    else
        printf '  [dry-run] rm -rf -- %s\n' "$UNLEASH_HOST_CARGO_TARGET_DIR"
    fi
fi
