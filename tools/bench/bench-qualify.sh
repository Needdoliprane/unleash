#!/bin/sh
# ROOT, 25 novembre : qualification obligatoire de `bench.sh` par exécution réelle, après tout
# changement du script (règle : ne jamais déployer un changement d'outil de banc avant de l'avoir
# qualifié ; `sh -n` ne suffit pas — le 25 novembre, un guillemet mal placé dans `run_logged` a
# rendu « Issue inconnue » tout contrôle pendant une heure).
# Vérifie, dans un banc dont la source <étiquette> est déjà transférée : prévol, puis un contrôle
# trivial par `run_logged`, et exige la ligne d'en-tête `source … commit=…`, un seul marqueur
# terminal et le code 0. Lecture seule pour le dépôt ; prend le verrou des bancs un instant.
# Usage : bench-qualify.sh <conteneur> <étiquette-de-source>
set -u
# Racine du dépôt qui contient ce script ; les journaux de qualification vont sous .claude/evidence/.
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(git -C "$here" rev-parse --show-toplevel)
bench_dir=$here
logs=${UNLEASH_BENCH_LOG_DIR:-$repo/.claude/evidence/bench-qualify}
mkdir -p "$logs"
bench=$1
label=$2
log=$logs/qualify-$label-$(date -u +%Y%m%dT%H%M%SZ).log

printf 'syntaxe : '
sh -n "$bench_dir/bench.sh" && printf 'ok\n' || { printf 'ERREUR DE SYNTAXE\n'; exit 2; }
printf 'empreinte : %s\n' "$(shasum -a 256 "$bench_dir/bench.sh" | cut -c1-16)"
sh "$bench_dir/bench.sh" preflight "$bench" | tail -n 1 || exit 3
code=0
UNLEASH_BENCH_SOURCE_LABEL=$label sh "$bench_dir/bench.sh" run "$bench" "$label-qualify" "$log" 120 \
    /bin/sh -c 'printf "qualifié : %s\n" "$(cargo +1.94.1 --version)"' || code=$?
printf 'contrôle : code %s, journal %s\n' "$code" "$log"
printf '%s\n' '--- en-tête et marqueur attendus'
head -n 1 "$log"
grep -n "__UNLEASH_BENCH_TERMINAL__ $label-qualify" "$log"
[ "$code" -eq 0 ] || { printf 'ÉCHEC : le contrôle trivial ne passe pas.\n'; exit 4; }
head -n 1 "$log" | grep -q "^source /work/src-$label commit=" || { printf 'ÉCHEC : en-tête de révision absent.\n'; exit 4; }
grep -q "qualifié : cargo" "$log" || { printf 'ÉCHEC : la commande invitée ne s est pas exécutée.\n'; exit 4; }
[ "$(grep -c "__UNLEASH_BENCH_TERMINAL__" "$log")" = 1 ] || { printf 'ÉCHEC : marqueur non unique.\n'; exit 4; }
printf 'QUALIFIÉ : %s\n' "$(shasum -a 256 "$bench_dir/bench.sh" | cut -c1-16)"
