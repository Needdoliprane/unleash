#!/bin/sh
# Réconcilie un `unleashd` orphelin laissé par un test dans le banc commun.
#
# Un test qui échoue par délai et lance le démon par un `Child` nu le laisse vivre dans le conteneur ;
# le contrôle d'inactivité de bench.sh refuse alors tout contrôle à tous les rédacteurs
# (« Processus à réconcilier »). Voir RETEX-013 dans .claude/dev/retours-experience.md.
#
# Conditions, toutes obligatoires, sinon sortie 3 sans effet :
#   1. le verrou des bancs est libre ;
#   2. dans le conteneur, aucun `cargo`, `rustc`, `clippy-driver`, `pnpm`, `node`, `unleash` (CLI),
#      worker ni binaire de test (`t_*`, `e2e_*`) ne tourne ;
#   3. chaque `unleashd` présent a docker-init pour parent (PPID 1) et un `--data-root` sous /tmp/.
# Action : SIGTERM, attente de 30 s, SIGKILL s'il survit ; retrait des seuls `--data-root` et
# `--rendezvous-dir` des démons arrêtés ; liste finale des processus.
#
# Usage : sh tools/bench/reconcile-orphan.sh [conteneur]   (défaut : le banc commun)
set -u
bench=${1:-unleash-bench-m4b-20261125}
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
git_common=$(git -C "$here" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || git_common=
lock_root=${UNLEASH_BENCH_LOCK_DIR:-${git_common:+$(dirname -- "$git_common")/.claude/cache/bench}}
if [ -n "$lock_root" ] && [ -d "$lock_root/hold" ]; then
    printf 'Verrou des bancs occupé (propriétaire %s) : un contrôle est en cours, rien à faire.\n' \
        "$(cat "$lock_root/hold/pid" 2>/dev/null || true)" >&2
    exit 3
fi
if ! timeout 60 docker --context desktop-linux top "$bench" -eo pid,ppid,etime,args > /dev/null 2>&1; then
    printf 'Banc %s injoignable.\n' "$bench" >&2
    exit 3
fi
printf '%s réconciliation demandée sur %s\n' "$(date -u +%H:%M:%SZ)" "$bench"
# La liste et la décision sont prises DANS le conteneur, d'un seul tenant (heredoc cité : rien n'est
# développé par l'hôte).
timeout 150 docker --context desktop-linux exec -i "$bench" /bin/sh -s <<'EOS'
set -u
busy=$(ps -eo comm | grep -E -x 'cargo|rustc|clippy-driver|pnpm|node|unleash|t_.*|e2e_.*|unleash-[a-z-]*' || true)
if [ -n "$busy" ]; then
    printf 'Un contrôle est en cours (%s) : rien à faire.\n' "$(printf '%s' "$busy" | tr '\n' ' ')" >&2
    exit 3
fi
pids=$(ps -eo pid,ppid,comm | awk '$2 == 1 && $3 == "unleashd" { print $1 }')
[ -n "$pids" ] || { echo 'aucun unleashd orphelin'; ps -eo pid,ppid,etimes,comm; exit 0; }
roots=
for p in $pids; do
    args=$(tr '\0' ' ' < "/proc/$p/cmdline")
    case $args in
        '/cargo-target/debug/unleashd '*--data-root\ /tmp/*) ;;
        *) printf 'PID %s inattendu : %s\n' "$p" "$args" >&2; exit 3 ;;
    esac
    root=$(printf '%s' "$args" | sed -n 's/.*--data-root \([^ ]*\).*/\1/p')
    rdv=$(printf '%s' "$args" | sed -n 's/.*--rendezvous-dir \([^ ]*\).*/\1/p')
    roots="$roots $root $rdv"
    echo "SIGTERM $p : $args"
    kill -TERM "$p"
done
i=0
while ps -eo comm | grep -qx unleashd && [ "$i" -lt 30 ]; do sleep 1; i=$((i + 1)); done
if ps -eo comm | grep -qx unleashd; then
    echo 'encore vivant après 30 s : SIGKILL'
    for p in $pids; do kill -KILL "$p" 2>/dev/null; done
    sleep 1
fi
for d in $roots; do
    case $d in
        /tmp/*) rm -rf -- "$d" ;;
    esac
done
echo "temporaires retirés :$roots"
echo '--- processus du banc'
ps -eo pid,ppid,etimes,comm
EOS
