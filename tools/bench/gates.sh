#!/bin/sh
# Gates du dépôt sur une source déjà transmise au banc (voir bench.sh source).
#
# Usage : gates.sh <conteneur> <label> [renderer|rust|fixture|all]
#
# Chaque contrôle garde son journal entier dans $UNLEASH_BENCH_LOGS/<label>-<contrôle>.log.
# Tous les contrôles demandés sont lancés, sauf les contrôles renderer qui suivent une
# installation en échec (un `resync` conserve `node_modules` : un test vert aurait pu tourner
# sous l'ancienne version). Le résumé donne le code de chacun ; le code de sortie du script est
# 0 si tous les contrôles sont verts, 1 sinon (échec ou non exécuté).
set -eu

# Une seule lecture du script, en mémoire : une modification du fichier ne touche que les invocations futures.
# Le drapeau porte le chemin du script : un script lancé par un autre (gates.sh vers bench.sh) se relit aussi.
if [ "${UNLEASH_BENCH_IN_MEMORY:-}" != "$0" ] && [ -f "$0" ]; then
    export UNLEASH_BENCH_IN_MEMORY="$0"
    exec sh -c "$(cat -- "$0")" "$0" "$@"
fi

bench_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
bench_sh=$bench_dir/bench.sh
repo=$(git -C "$bench_dir" rev-parse --show-toplevel)
toolchain=1.94.1
cd_args="--locked --offline"
container=$1
label=$2
scope=${3:-all}
logs=${UNLEASH_BENCH_LOGS:-$repo/.claude/cache/bench/logs}
results=
failed=0
code=0
step_ran_tests=0
mkdir -p "$logs"

record() {
    results="$results $1:$2"
}

step() {
    name=$1
    shift
    limit=$1
    shift
    code=0
    UNLEASH_BENCH_SOURCE_LABEL=$label sh "$bench_sh" run "$container" "$label-$name" "$logs/$label-$name.log" "$limit" "$@" || code=$?
    result=$code
    # Garde de dérive : un contrôle réglé pour exécuter des tests ($step_ran_tests) qui sort à 0 sans
    # aucun test exécuté est un vert vide — filtre ou liste d'exclusion trop large, test renommé.
    if [ "$code" -eq 0 ] && [ "$step_ran_tests" -eq 1 ] &&
        ! grep -Eq '^test .* \.\.\. .*(ok|FAILED)' "$logs/$label-$name.log"; then
        printf '%s : aucun test exécuté, sortie 0 refusée\n' "$name" >&2
        result=aucun-test
    fi
    record "$name" "$result"
    [ "$result" = 0 ] || failed=1
    return 0
}

skip() {
    printf '%s non exécuté : %s\n' "$1" "$2" >&2
    record "$1" "non-execute"
    failed=1
}

summary() {
    printf '\n%s\n' "Résumé des gates pour $label :"
    printf '%-18s %s\n' contrôle code
    for line in $results; do
        printf '%-18s %s\n' "${line%%:*}" "${line##*:}"
    done
}

# Tests à binaires de fixture : les tests `#[ignore]` qui démarrent dès que leur binaire, construit
# depuis la même source, leur est désigné. Les gates construisent ces binaires juste avant : sur un
# volume de compilation partagé, un binaire déjà présent peut venir d'un autre arbre (RETEX-010).
# Mêmes commandes dans .github/workflows/ci.yml, hors `--locked --offline` ; même liste d'exclusion.
# Un `#[ignore]` n'est pas toujours un test :
# - entrée de fixture fille : fonction lancée seulement par son parent, avec un argv exact et un
#   environnement propriétaire (dont `::wave3ba_process_host_driver`, `::w3b_process_host_driver` et
#   `::track_b_process_host_driver` lorsque l'hôte de repli auto-hébergé est invoqué). Seule, elle panique ou tourne à vide : écartée par `--skip`.
#   Le motif `::nom` ancre le nom de fonction à l'arborescence des modules.
#   Toute entrée nouvelle s'inscrit ici et dans ci.yml : absente de la liste, elle serait lancée
#   seule, et le gate ne rougit que si elle échoue.
# - `live_` : préfixe du nom de tout test payant (règle de test), qu'aucun autre test ne porte.
#   Aucun test payant ne démarre ici.
# - `t_f002_mysql_` : tests d'intégration MySQL 8.4 TLS qui exigent une instance MySQL jetable
#   dédiée, hors du banc de binaires de fixture.
# - `t_lot5_aiguard_bin_` : test d'intégration croisée opt-in contre un binaire externe
#   `agentsandbox` (`UNLEASH_TEST_AIGUARD_BIN`), hors dépôt Unleash.
# Une passe verte sans aucun test exécuté est refusée ($step_ran_tests).
# Les tests propres à macOS (module `provider_service_evaluation::tests`, fixtures TCP
# de `unleash-platform`) ne sont pas compilés sous Linux : ils tournent sur le runner macOS de la CI.
# La portée `fixture` suppose le renderer installé et construit (le crate de la GUI l'exige).
fixture_bins="--bin unleash --bin unleash-process-host --bin unleash-agent-worker"
fixture_skips="--skip live_ --skip local_ollama_e2e_ --skip t_f002_mysql_ --skip t_lot5_aiguard_bin_ --skip t_aiguard_live_cross_ --skip ::nominal_generation_listener_fixture --skip ::ollama_fixture_child --skip ::terminal_c5_daemon_fixture --skip ::terminal_c5_worker_fixture --skip ::cli_input_worker --skip ::terminal_log_rotation_worker --skip ::terminal_worker_entrypoint --skip ::terminal_renewal_daemon_fixture --skip ::native_host_fixture --skip ::daemon_before_renewal_handshake --skip ::daemon_after_renewal_handshake --skip ::resize_worker --skip ::wave3ba_process_host_driver --skip ::w3b_process_host_driver --skip ::track_b_process_host_driver --skip c5_eof_tracker_fixture --skip listener_fixture_child --skip connection_fixture_child --skip ownership_listener_fixture_child"
fixture_env="env -u UNLEASH_LIVE_TESTS UNLEASH_TEST_AGENT_WORKER_BIN=/cargo-target/debug/unleash-agent-worker UNLEASH_TEST_PROCESS_HOST_BIN=/cargo-target/debug/unleash-process-host UNLEASH_F012_CLI_BIN=/cargo-target/debug/unleash UNLEASH_TEST_CLI_BIN=/cargo-target/debug/unleash"

case $scope in
    renderer|rust|fixture|all) ;;
    *) sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac

if [ "$scope" != rust ] && [ "$scope" != fixture ]; then
    # Mêmes commandes que .github/workflows/ci.yml, avec le magasin préchargé hors réseau.
    step renderer-install 900 pnpm --dir apps/gui-renderer install --frozen-lockfile --offline --store-dir /opt/pnpm-store
    if [ "$code" -eq 0 ]; then
        step renderer-format 900 pnpm --dir apps/gui-renderer run format:check
        step renderer-typecheck 900 pnpm --dir apps/gui-renderer run typecheck
        step renderer-lint 900 pnpm --dir apps/gui-renderer run lint
        step renderer-test 1800 pnpm --dir apps/gui-renderer test
        step renderer-build 1800 pnpm --dir apps/gui-renderer run build
    else
        skip renderer-format 'installation du renderer en echec'
        skip renderer-typecheck 'installation du renderer en echec'
        skip renderer-lint 'installation du renderer en echec'
        skip renderer-test 'installation du renderer en echec'
        skip renderer-build 'installation du renderer en echec'
    fi
fi

if [ "$scope" != renderer ] && [ "$scope" != fixture ]; then
    # shellcheck disable=SC2086
    step fmt 900 cargo "+$toolchain" fmt --all -- --check
    # shellcheck disable=SC2086
    step clippy 5400 cargo "+$toolchain" clippy --workspace --all-targets --all-features $cd_args -- -D warnings
    # shellcheck disable=SC2086
    step test 10800 cargo "+$toolchain" test --workspace --all-features $cd_args --no-fail-fast
    # shellcheck disable=SC2086
    step doc 3600 env RUSTDOCFLAGS=-D\ warnings cargo "+$toolchain" doc --workspace --no-deps $cd_args
fi

if [ "$scope" != renderer ]; then
    # shellcheck disable=SC2086
    step fixture-build 5400 cargo "+$toolchain" build --workspace --all-features $cd_args $fixture_bins
    if [ "$code" -eq 0 ]; then
        step_ran_tests=1
        # shellcheck disable=SC2086
        step fixture-test 10800 $fixture_env cargo "+$toolchain" test --workspace --all-features $cd_args --no-fail-fast -- --ignored $fixture_skips
        ran=$(grep -Ec '^test .* \.\.\. .*(ok|FAILED)' "$logs/$label-fixture-test.log" 2>/dev/null || :)
        printf 'tests exécutés (%s) : %s\n' fixture-test "${ran:-0}"
    else
        # Un binaire resté sur le volume peut venir d'un autre arbre : le tester ne prouve rien.
        skip fixture-test 'construction des binaires de fixture en echec'
    fi
fi

summary
exit "$failed"
