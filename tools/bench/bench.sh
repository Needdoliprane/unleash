#!/bin/sh
# Banc de qualification Unleash. Sources Git et archives dans un conteneur isolé.
#
# Usage :
#   bench.sh preflight <conteneur>
#   bench.sh create <conteneur> [--cpus N] [--memory T]
#   bench.sh source <conteneur> <label> <révision-git>
#   bench.sh source-package <conteneur> <label> <archive> <révision-git> <sha256-archive>
#   bench.sh resync <conteneur> <label> <révision-git>
#   bench.sh renderer <conteneur> <label> <journal> <délai-s> <script-pnpm...>
#   bench.sh cargo <conteneur> <label> <journal> <délai-s> <arguments-cargo...>
#   bench.sh run <conteneur> <label> <journal> <délai-s> <commande-invitée...>
#   bench.sh shell <conteneur> <commande...>
#
# Le sélecteur shared réutilise le banc et les volumes communs. Avec un nom explicite,
# UNLEASH_BENCH_STORAGE=tmpfs utilise le tmpfs /tmp d'un banc existant.
# Les sources et les builds de ce mode disparaissent à l'arrêt du conteneur.
#
# Le conteneur sans réseau utilise init Docker et le registre Cargo hôte en lecture seule.
# Le target Cargo reste hors du partage SMB, dans un volume Docker par défaut.
# `RUSTFLAGS=-D warnings` est fixé comme dans la CI.
set -eu

# Une seule lecture du script, en mémoire : une modification du fichier ne touche que les invocations futures.
# Le drapeau porte le chemin du script : un script lancé par un autre (gates.sh vers bench.sh) se relit aussi.
if [ "${UNLEASH_BENCH_IN_MEMORY:-}" != "$0" ] && [ -f "$0" ]; then
    export UNLEASH_BENCH_IN_MEMORY="$0"
    exec sh -c "$(cat -- "$0")" "$0" "$@"
fi

# Racine du dépôt (checkout ou worktree) qui contient ce script : les sources en sont lues par git archive.
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(git -C "$here" rev-parse --show-toplevel)
context=desktop-linux
socket=$HOME/.docker/run/docker.sock
registry=$HOME/.cargo/registry
# Verrou global des bancs (voir acquire_bench_lock) ; hors partage des preuves. Un seul dossier
# pour tous les worktrees du dépôt, donc pour tous les bancs de la machine : le checkout racine.
git_common=$(git -C "$here" rev-parse --git-common-dir)
case $git_common in /*) ;; *) git_common=$here/$git_common ;; esac
lock_root=${UNLEASH_BENCH_LOCK_DIR:-$(dirname -- "$git_common")/.claude/cache/bench}
shared_name=unleash-bench-m4b-20261125
shared_image=unleash-bench:1.94.1-bookworm-20261124
shared_home=unleash-bench-$shared_name-cargo-home
shared_target=unleash-bench-unleash-bench-m2-20261124-target
image=${UNLEASH_BENCH_IMAGE:-$shared_image}
toolchain=1.94.1
bench_label=${UNLEASH_BENCH_LABEL:-tools/bench}

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

case ${UNLEASH_BENCH_STORAGE:-} in
    '') bench_root='' bench_tmp=/tmp ;;
    tmpfs)
        bench_root=/tmp/unleash-bench-tmpfs
        bench_tmp=$bench_root/tmp
        ;;
    *) usage ;;
esac
bench_work=$bench_root/work
bench_cargo_home=$bench_root/cargo-home
bench_target=$bench_root/cargo-target

dock() {
    # Variable propre à dock : ne jamais écraser `limit`, le délai du contrôle en cours.
    dock_limit=$1
    shift
    timeout --kill-after=5s "$dock_limit" docker --context "$context" "$@"
}

api_ok() {
    [ "$(dock 90s context inspect "$context" --format '{{.Endpoints.docker.Host}}')" = "unix://$socket" ] || return 1
    [ "$(curl --connect-timeout 10 --max-time 60 --unix-socket "$socket" -fsS http://localhost/_ping 2>/dev/null)" = OK ]
}

verify_shared_layout() {
    image_id=$(dock 90s image inspect --format '{{.Id}}' "$shared_image") || return 3
    layout=$(dock 90s container inspect --format '{{.Image}}
{{range .Mounts}}{{if eq .Destination "/cargo-home"}}{{.Type}} {{.Name}} {{.RW}}{{end}}{{end}}
{{range .Mounts}}{{if eq .Destination "/cargo-target"}}{{.Type}} {{.Name}} {{.RW}}{{end}}{{end}}
{{range .Mounts}}{{if eq .Destination "/usr/local/cargo/registry"}}{{.Type}} {{.RW}} {{.Source}}{{end}}{{end}}' "$shared_name") || return 3
    expected="$image_id
volume $shared_home true
volume $shared_target true
bind false "
    # Docker Desktop peut présenter le bind hôte sous le préfixe de sa VM.
    case $layout in
        "$expected$registry"|"$expected/host_mnt$registry"|"$expected/run/desktop/mnt/host$registry") return 0 ;;
    esac
    printf 'Image ou montages inattendus pour %s. Configuration observée\n%s\n' "$shared_name" "$layout" >&2
    return 3
}

require_bench() {
    api_ok || { printf '%s\n' "L'API Docker ne répond pas sur $socket." >&2; exit 3; }
    state=$(dock 90s inspect --format '{{.State.Status}} {{.HostConfig.NetworkMode}}' "$1")
    [ "$state" = 'running none' ] || {
        printf 'Conteneur %s dans l état %s ; banc arrêté ou réseau inattendu, réconciliation requise.\n' "$1" "$state" >&2
        exit 3
    }
    if [ "$shared" = true ]; then verify_shared_layout; fi
}

# Nom du volume Docker monté sur /cargo-target par un banc nommé (vide pour un montage sans nom).
shared_volume_mounted() {
    dock 90s container inspect --format '{{range .Mounts}}{{if eq .Destination "/cargo-target"}}{{.Name}}{{end}}{{end}}' "$1" 2>/dev/null || true
}

# Le démon exige une colonne PID dès que des options ps sont fournies à docker top.
require_idle() {
    processes=$(dock 240s top "$1" -eo pid,comm)
    printf '%s\n' "$processes" | awk '
        NR == 1 { next }
        /^[[:space:]]*[0-9]+[[:space:]]+(docker-init|tini|sleep)[[:space:]]*$/ { next }
        { exit 1 }
    ' || { printf 'Processus à réconcilier dans le banc %s :\n%s\n' "$1" "$processes" >&2; exit 3; }
}

prepare_storage() {
    [ -n "$bench_root" ] || return 0
    storage_bench=$1
    shift
    dock 240s exec "$storage_bench" python3 -c '
import os
from pathlib import Path
import sys

root, work, cargo_home, target, temp, *source_paths = map(Path, sys.argv[1:])
tmpfs_mounted = False
with open("/proc/self/mountinfo", encoding="utf-8") as mounts:
    for line in mounts:
        mount, filesystem = line.split(" - ", 1)
        point, options = mount.split()[4:6]
        if point == "/tmp":
            if filesystem.split()[0] != "tmpfs" or "rw" not in options.split(","):
                sys.exit("Le banc exige un montage tmpfs inscriptible sur /tmp.")
            tmpfs_mounted = True
        if point == str(root) or point.startswith(f"{root}/"):
            sys.exit(f"Montage imbriqué refusé sous {root}.")
if not tmpfs_mounted:
    sys.exit("Montage tmpfs absent sur /tmp.")

roots = (root, work, cargo_home, target, temp)
for path in (*roots, *source_paths):
    if path.resolve() != path:
        sys.exit(f"Chemin de stockage indirect refusé ({path}).")

registry = "/usr/local/cargo/registry"
if not os.path.isdir(registry) or not os.access(registry, os.R_OK | os.X_OK):
    sys.exit("Le registre Cargo existant est inaccessible.")
for path in roots:
    path.mkdir(exist_ok=True)

link = cargo_home / "registry"
if not os.path.lexists(link):
    try:
        os.symlink(registry, link)
    except FileExistsError:
        pass
if not link.is_symlink() or os.readlink(link) != registry:
    sys.exit(f"Lien du registre Cargo incohérent ({link}).")
    ' "$bench_root" "$bench_work" "$bench_cargo_home" "$bench_target" "$bench_tmp" "$@"
}

set_source_dir() {
    case $1 in ''|*[!a-zA-Z0-9._-]*) usage ;; esac
    source_dir=$bench_work/src-$1
}

# Verrou global des bancs : un seul contrôle (compilation puis exécution) à la fois sur le
# volume de compilation partagé, pour que les binaires déversés (`unleashd`,
# `unleash-process-host`) soient toujours ceux de l'arbre du banc qui exécute. Le verrou est un
# dossier créé par `mkdir` (atomique). Seul le propriétaire le libère à la fin du contrôle.
acquire_bench_lock() {
    [ -d "$lock_dir" ] || {
        printf 'Répertoire du verrou des bancs absent (%s).\n' "$lock_dir" >&2
        return 3
    }
    lock=$lock_dir/hold
    deadline=
    until mkdir "$lock" 2>/dev/null; do
        owner=$(cat "$lock/pid" 2>/dev/null || true)
        if [ -n "$owner" ] && ! kill -0 "$owner" 2>/dev/null &&
            [ "$(cat "$lock/pid" 2>/dev/null || true)" = "$owner" ]; then
            printf 'Verrou %s conservé. PID %s absent ou inaccessible, réconcilier le banc avant reprise.\n' "$lock" "$owner" >&2
            return 3
        fi
        now=$(date +%s)
        if [ -z "$deadline" ]; then
            deadline=$((now + 4 * 60 * 60))
            printf 'Attente du verrou des bancs : un seul contrôle à la fois sur le volume partagé.\n' >&2
        fi
        if [ "$now" -ge "$deadline" ]; then
            printf 'Verrou des bancs occupé depuis plus de quatre heures ; abandon.\n' >&2
            return 3
        fi
        sleep 2
    done
    printf '%s\n' "$$" > "$lock/pid"
    lock_owned=true
}

finish_operation() {
    trap '' INT TERM
    if [ "$lock_owned" = true ] && [ "$(cat "$lock_dir/hold/pid" 2>/dev/null)" = "$$" ]; then
        rm -f "$lock_dir/hold/pid"
        rmdir "$lock_dir/hold" 2>/dev/null || true
    fi
    if [ -n "$source_archive" ]; then rm -f -- "$source_archive"; fi
}

write_probe() {
    dir=$1
    # shellcheck disable=SC2016
    dock 240s exec "$bench" /bin/sh -eu -c '
        mkdir -p "$1"
        marker=$(mktemp "$1/.bench-write.XXXXXX")
        printf "%s\n" ready > "$marker"
        [ "$(cat "$marker")" = ready ]
        rm -- "$marker"
    ' sh "$dir"
}

cmd_preflight() {
    [ $# -eq 1 ] || usage
    bench=$1
    require_bench "$bench"
    require_idle "$bench"
    prepare_storage "$bench"
    if [ -n "$bench_root" ]; then
        set -- -e "CARGO_HOME=$bench_cargo_home" -e "CARGO_TARGET_DIR=$bench_target" -e "TMPDIR=$bench_tmp"
    else
        set --
    fi
    # shellcheck disable=SC2016
    dock 240s exec "$@" "$bench" /bin/sh -eu -c '
        printf "Commande exécutée dans le banc : rustc %s, git %s, node %s, pnpm %s\n" \
            "$(rustc +"$1" --version | cut -d" " -f2)" "$(git --version | cut -d" " -f3)" \
            "$(node --version)" "$(pnpm --version)"
    ' sh "$toolchain"
    for dir in "$bench_work" "$bench_tmp" "$bench_target" "$bench_cargo_home"; do
        write_probe "$dir"
    done
    [ "$(dock 240s exec "$bench" readlink "$bench_cargo_home/registry")" = /usr/local/cargo/registry ] || {
        printf '%s\n' 'Le registre Cargo du banc ne pointe pas vers le montage en lecture seule.' >&2
        exit 3
    }
    dock 240s exec "$bench" /bin/sh -eu -c 'pkg-config --exists gdk-3.0 webkit2gtk-4.1 && printf "%s\n" "GTK3 et WebKitGTK présents."'
    printf '%s\n' "Prévol du banc $bench réussi : commande exécutée, écritures vérifiées."
}

cmd_create() {
    [ $# -ge 1 ] || usage
    [ -z "$bench_root" ] || {
        printf '%s\n' 'Le mode tmpfs exige un conteneur de banc existant.' >&2
        return 2
    }
    name=$1
    shift
    cpus=4
    memory=20g
    while [ $# -gt 0 ]; do
        case $1 in
            --cpus) cpus=$2; shift 2 ;;
            --memory) memory=$2; shift 2 ;;
            *) usage ;;
        esac
    done
    api_ok || return 3
    default_target=unleash-bench-$name-target
    if [ "$name" = "$shared_name" ]; then default_target=$shared_target; fi
    target_volume=${UNLEASH_BENCH_TARGET_VOLUME:-$default_target}
    if [ "$shared" = true ]; then
        acquire_bench_lock
        existing=$(dock 90s container ls --all --filter "name=^/${name}$" --format '{{.Names}}')
        if [ -n "$existing" ]; then
            require_bench "$name"
            printf 'Banc commun %s réutilisé avec ses volumes.\n' "$name"
            return 0
        fi
        dock 90s volume inspect "$shared_home" "$shared_target" >/dev/null || {
            printf 'La recréation de %s exige les deux volumes communs existants.\n' "$name" >&2
            return 3
        }
        set -- --pull=never
    fi
    dock 900s run "$@" --detach --name "$name" --label io.unleash.bench="$bench_label" \
        --init --network none --cpus "$cpus" --memory "$memory" --pids-limit 4096 \
        --mount "type=bind,source=$registry,target=/usr/local/cargo/registry,readonly" \
        --mount "type=volume,source=unleash-bench-$name-cargo-home,target=/cargo-home" \
        --mount "type=volume,source=$target_volume,target=/cargo-target" \
        "$image" sleep infinity
    if [ "$shared" = true ]; then require_bench "$name"; fi
    dock 300s exec "$name" /bin/sh -eu -c '
        mkdir -p /work /cargo-home /cargo-target
        ln -sfn /usr/local/cargo/registry /cargo-home/registry
    '
    printf '%s\n' "Conteneur $name créé (réseau aucun, $cpus CPU, $memory)."
}

prepare_archive() {
    # Contrôler le statut de git archive avant de modifier la source dans le banc.
    source_archive=$(mktemp "$lock_dir/source-archive.XXXXXXXX")
    git -C "$repo" archive --format=tar "$1" \
        Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml clippy.toml deny.toml \
        crates apps .claude ':(exclude).claude/state' > "$source_archive"
}

prepare_source() {
    if [ "$1" = "$shared_name" ]; then acquire_bench_lock; fi
    require_bench "$1"
    require_idle "$1"
    prepare_storage "$1" "$source_dir"
}

archive_into() {
    # $1 conteneur, $2 répertoire cible, $3 commit.
    # shellcheck disable=SC2016
    dock 1800s exec -i "$1" /bin/sh -eu -c '
        tar -m -x -C "$1"
        printf "%s\n" "$2" > "$1/.unleash-source-sha"
    ' sh "$2" "$3" < "$source_archive"
}

cmd_source() {
    [ $# -eq 3 ] || usage
    bench=$1 label=$2 rev=$3
    set_source_dir "$label"
    dir=$source_dir
    commit=$(git -C "$repo" rev-parse --verify --end-of-options "$rev^{commit}")
    prepare_source "$bench"
    # Chemins suivis seulement : ni node_modules, ni dist, ni état, ni preuves.
    # shellcheck disable=SC2016
    dock 240s exec "$bench" /bin/sh -eu -c '[ ! -e "$1" ] || { printf "%s\n" "Source déjà présente : $1" >&2; exit 3; }' sh "$dir"
    prepare_archive "$commit"
    # shellcheck disable=SC2016
    dock 240s exec "$bench" /bin/sh -eu -c 'mkdir -p "$1"' sh "$dir"
    archive_into "$bench" "$dir" "$commit"
    printf 'source %s commit=%s dir=%s\n' "$label" "$commit" "$dir"
}

cmd_source_package() {
    [ $# -eq 5 ] || usage
    bench=$1 label=$2 package=$3 rev=$4 digest=$5
    set_source_dir "$label"
    case $digest in ''|*[!0-9a-f]*) usage ;; esac
    [ "${#digest}" -eq 64 ] || usage
    [ -f "$package" ] || usage
    commit=$(git -C "$repo" rev-parse --verify --end-of-options "$rev^{commit}")
    local_hash=$(shasum -a 256 < "$package")
    if [ "${local_hash%% *}" != "$digest" ]; then
        printf '%s\n' "L’empreinte du paquet diffère du reçu." >&2
        exit 3
    fi
    dir=$source_dir
    prepare_source "$bench"
    # shellcheck disable=SC2016
    dock 1800s exec -i "$bench" /bin/sh -eu -c '
        [ ! -e "$1" ] || { printf "%s\n" "Source déjà présente dans $1." >&2; exit 3; }
        staging=$(mktemp -d "$4/.source-package.XXXXXXXX")
        trap "rm -rf -- \"\$staging\"" EXIT
        trap "exit 130" INT
        trap "exit 143" TERM
        cat > "$staging/source.tar.gz"
        if ! printf "%s  %s\n" "$3" "$staging/source.tar.gz" | sha256sum --check --status -; then
            printf "%s\n" "Empreinte du paquet différente dans le banc." >&2
            exit 3
        fi
        source_tree=$staging/source
        mkdir "$source_tree"
        tar -m -xzf "$staging/source.tar.gz" --strip-components=1 -C "$source_tree"
        for input in Cargo.lock apps/gui-renderer/pnpm-lock.yaml sbom.cdx.json THIRD-PARTY-LICENSES; do
            [ -f "$source_tree/$input" ] || { printf "Fichier absent du paquet extrait. %s\n" "$input" >&2; exit 3; }
        done
        printf "%s\n" "$2" > "$source_tree/.unleash-source-sha"
        printf "%s\n" "$3" > "$source_tree/.unleash-source-package-sha256"
        mv -T --no-clobber -- "$source_tree" "$1"
        [ ! -e "$source_tree" ] || { printf "%s\n" "Source déjà présente dans $1." >&2; exit 3; }
    ' sh "$dir" "$commit" "$digest" "$bench_work" < "$package"
    printf 'source %s commit=%s archive_sha256=%s dir=%s\n' "$label" "$commit" "$digest" "$dir"
}

cmd_resync() {
    # Révision suivante d'une source déjà transférée : remplace l'arbre, garde node_modules et dist.
    [ $# -eq 3 ] || usage
    bench=$1 label=$2 rev=$3
    set_source_dir "$label"
    dir=$source_dir
    commit=$(git -C "$repo" rev-parse --verify --end-of-options "$rev^{commit}")
    prepare_source "$bench"
    prepare_archive "$commit"
    # shellcheck disable=SC2016
    dock 1800s exec "$bench" /bin/sh -eu -c '
        src=$1 keep=${1%/*}/.resync-${1##*/}
        [ -d "$src" ] || { printf "%s\n" "Source absente : $src" >&2; exit 3; }
        rm -rf "$keep"
        mkdir -p "$keep"
        for name in node_modules dist; do
            if [ -d "$src/apps/gui-renderer/$name" ]; then
                mv "$src/apps/gui-renderer/$name" "$keep/$name"
            fi
        done
        rm -rf "$src"
        mkdir -p "$src"
    ' sh "$dir"
    archive_into "$bench" "$dir" "$commit"
    # shellcheck disable=SC2016
    dock 600s exec "$bench" /bin/sh -eu -c '
        src=$1 keep=${1%/*}/.resync-${1##*/}
        mkdir -p "$src/apps/gui-renderer"
        for name in node_modules dist; do
            if [ -d "$keep/$name" ]; then
                mv "$keep/$name" "$src/apps/gui-renderer/$name"
            fi
        done
        rmdir "$keep"
    ' sh "$dir"
    printf 'resync %s commit=%s dir=%s\n' "$label" "$commit" "$dir"
}

run_logged() {
    # $1 conteneur, $2 label, $3 journal, $4 délai, $5 répertoire, reste : commande invitée.
    bench=$1 label=$2 log=$3 limit=$4 dir=$5
    shift 5
    acquire_bench_lock
    require_bench "$bench"
    require_idle "$bench"
    set_source_dir "${source_label:-$label}"
    tree=$source_dir
    last_tree_file=$bench_target/.unleash-last-tree
    prepare_storage "$bench" "$tree" "$dir" "$last_tree_file"
    if [ -n "${UNLEASH_BENCH_SOURCE_SHA:-}" ]; then
        actual=$(dock 240s exec "$bench" cat "$tree/.unleash-source-sha") || return 3
        if [ "$actual" != "$UNLEASH_BENCH_SOURCE_SHA" ]; then
            printf 'Révision différente dans %s. Attendu %s, lu %s.\n' "$tree" "$UNLEASH_BENCH_SOURCE_SHA" "$actual" >&2
            return 3
        fi
    fi
    status=0
    # Volume partagé, arbres différents : les artefacts des crates du dépôt ne dépendent pas du
    # chemin des sources. Si un autre arbre a compilé depuis le dernier contrôle de celui-ci,
    # Cargo les croirait à jour et lierait le code de l'autre arbre. On rend alors les sources
    # du dépôt plus récentes que ces artefacts, ce qui force leur recompilation ; les dépendances
    # du registre, identiques d'un arbre à l'autre, restent réutilisées.
    # Seule une commande qui compile écrit la marque (une commande pnpm ne compile rien).
    case ${1:-} in
        pnpm) ;;
        *)
            # shellcheck disable=SC2016
            last_tree=$(dock 240s exec "$bench" /bin/sh -c 'cat "$1" 2>/dev/null || true' sh "$last_tree_file")
            if [ "$last_tree" != "$tree" ]; then
                # shellcheck disable=SC2016
                dock 1200s exec "$bench" /bin/sh -eu -c '
                    [ -s "$1/.unleash-source-sha" ] || exit 0
                    cd "$1"
                    find crates Cargo.toml Cargo.lock -type f -exec touch {} +
                    printf "%s\n" "$1" > "$2"
                ' sh "$tree" "$last_tree_file"
            fi
            ;;
    esac
    # Profil de campagne (ni cache incrémental ni debuginfo) dès que le volume de compilation est le
    # volume commun : un banc nommé qui le monte sans le sélecteur `shared` compilerait une seconde
    # famille d'artefacts, plus de 100 Go par campagne, et sature le disque de la machine virtuelle
    # (RETEX-012). Avec `shared`, la disposition est déjà vérifiée : pas d'inspection.
    if [ "$shared" = true ] || [ "$(shared_volume_mounted "$bench")" = "$shared_target" ]; then
        set -- env CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 "$@"
    fi
    # Garde d'espace libre sur le volume de compilation : plein, il bloque tous les bancs et les
    # autres projets de la machine virtuelle (RETEX-012). Seuil par défaut 20 Gio. Une mesure
    # impossible ne bloque pas le contrôle.
    free_kib=$(dock 60s exec "$bench" /bin/sh -c 'df -Pk "$1" | awk "NR == 2 { print \$4 }"' sh "$bench_target" 2>/dev/null || true)
    case $free_kib in ''|*[!0-9]*) free_kib= ;; esac
    if [ -n "$free_kib" ] && [ "$free_kib" -lt "${UNLEASH_BENCH_MIN_FREE_KIB:-20971520}" ]; then
        printf 'Espace insuffisant sur le volume de compilation de %s : %s Kio libres, seuil %s Kio. Nettoyer le volume avant de compiler (RETEX-012).\n' \
            "$bench" "$free_kib" "${UNLEASH_BENCH_MIN_FREE_KIB:-20971520}" >&2
        return 3
    fi
    # shellcheck disable=SC2016
    dock $((limit + 600))s exec -e "CARGO_HOME=$bench_cargo_home" -e "CARGO_TARGET_DIR=$bench_target" \
        "$bench" /bin/sh -c '
        tree=$1 dir=$2 label=$3 limit=$4 tmpdir=$5
        shift 5
        cd "$dir" || exit 3
        commit=$(cat "$tree/.unleash-source-sha" 2>/dev/null || :)
        case $commit in *[!0-9a-f]*) commit= ;; esac
        case ${#commit} in
            40|64) ;;
            *) printf "Révision Git absente ou invalide dans %s. Utiliser source ou resync.\n" "$tree" >&2; exit 3 ;;
        esac
        printf "source %s commit=%s\n" "$tree" "$commit"
        if [ -e "$tree/.unleash-source-package-sha256" ]; then
            archive_digest=$(cat "$tree/.unleash-source-package-sha256") || exit 3
            case $archive_digest in ""|*[!0-9a-f]*) exit 3 ;; esac
            [ "${#archive_digest}" -eq 64 ] || exit 3
            printf "source archive_sha256=%s\n" "$archive_digest"
        fi
        export CARGO_TERM_COLOR=never
        [ -z "$tmpdir" ] || export TMPDIR="$tmpdir"
        export CI=1
        export RUSTFLAGS="-D warnings"
        timeout --kill-after=20s "$limit" "$@"
        status=$?
        # 0 : succès ; 1 : fmt --check, clippy ou test en échec ; 101 : erreur cargo.
        case "$status" in
            0|1|101) printf "__UNLEASH_BENCH_TERMINAL__ %s %s\n" "$label" "$status" ;;
        esac
        exit "$status"
    ' sh "$tree" "$dir" "$label" "$limit" "${bench_root:+$bench_tmp}" "$@" > "$log" 2>&1 || status=$?
    marker="__UNLEASH_BENCH_TERMINAL__ $label $status"
    count=$(grep -Fxc "$marker" "$log" || :)
    if [ "$count" != 1 ]; then
        printf 'Issue inconnue pour %s : code %s, marqueur %s fois, journal %s\n' "$label" "$status" "$count" "$log" >&2
        return 3
    fi
    printf '%s code %s, journal %s\n' "$label" "$status" "$log"
    return "$status"
}

source_label=${UNLEASH_BENCH_SOURCE_LABEL:-}

cmd_cargo() {
    [ $# -ge 5 ] || usage
    bench=$1 label=$2 log=$3 limit=$4
    shift 4
    set_source_dir "${source_label:-$label}"
    dir=$source_dir
    printf 'cargo %s : %s\n' "$label" "$*" >> "$log"
    run_logged "$bench" "$label" "$log" "$limit" "$dir" cargo "+$toolchain" "$@"
}

cmd_renderer() {
    [ $# -ge 5 ] || usage
    bench=$1 label=$2 log=$3 limit=$4
    shift 4
    set_source_dir "${source_label:-$label}"
    dir=$source_dir/apps/gui-renderer
    printf 'renderer %s : %s\n' "$label" "$*" >> "$log"
    run_logged "$bench" "$label" "$log" "$limit" "$dir" pnpm "$@"
}

cmd_run() {
    # Commande invitée complète, exécutée dans la source du label (ex. env RUSTDOCFLAGS=...).
    # UNLEASH_BENCH_SOURCE_LABEL détache la source du nom du journal d'étape.
    [ $# -ge 5 ] || usage
    bench=$1 label=$2 log=$3 limit=$4
    shift 4
    set_source_dir "${source_label:-$label}"
    dir=$source_dir
    printf 'run %s : %s\n' "$label" "$*" >> "$log"
    run_logged "$bench" "$label" "$log" "$limit" "$dir" "$@"
}

cmd_shell() {
    [ $# -ge 2 ] || usage
    bench=$1
    shift
    require_bench "$bench"
    prepare_storage "$bench"
    # shellcheck disable=SC2016
    set -- "$bench" /bin/sh -c 'work=$1; shift; cd "$work" && exec /bin/sh -c "$*"' sh "$bench_work" "$@"
    if [ -n "$bench_root" ]; then
        set -- -e "CARGO_HOME=$bench_cargo_home" -e "CARGO_TARGET_DIR=$bench_target" -e "TMPDIR=$bench_tmp" "$@"
    fi
    exec timeout --kill-after=5s "${UNLEASH_BENCH_SHELL_LIMIT:-900s}" docker --context "$context" exec "$@"
}

[ $# -ge 2 ] || usage
command=$1
shift
shared=false
if [ "$1" = shared ]; then
    shared=true
    shift
    set -- "$shared_name" "$@"
    if [ -n "$bench_root" ] || [ "$image" != "$shared_image" ] ||
        [ "${UNLEASH_BENCH_TARGET_VOLUME:-$shared_target}" != "$shared_target" ]; then
        printf '%s\n' 'shared exige son image et ses volumes communs. Pour un autre stockage, utiliser le nom explicite.' >&2
        exit 2
    fi
    case $command in
        run|cargo|renderer)
            sha=${UNLEASH_BENCH_SOURCE_SHA:-}
            case $sha in *[!0-9a-f]*) sha= ;; esac
            case ${#sha} in
                40|64) ;;
                *) printf 'UNLEASH_BENCH_SOURCE_SHA doit être un SHA Git complet pour %s shared.\n' "$command" >&2; exit 2 ;;
            esac
            ;;
    esac
fi
if [ -z "$bench_root" ]; then
    mkdir -p "$lock_root"
fi
lock_dir=$lock_root
lock_owned=false
source_archive=
trap 'finish_operation' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
case $command in
    preflight) cmd_preflight "$@" ;;
    create) cmd_create "$@" ;;
    source) cmd_source "$@" ;;
    source-package) cmd_source_package "$@" ;;
    resync) cmd_resync "$@" ;;
    renderer) cmd_renderer "$@" ;;
    cargo) cmd_cargo "$@" ;;
    run) cmd_run "$@" ;;
    shell) cmd_shell "$@" ;;
    *) usage ;;
esac
