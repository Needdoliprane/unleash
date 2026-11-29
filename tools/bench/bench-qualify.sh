#!/bin/sh
# ROOT, 25 novembre : qualification obligatoire de `bench.sh` par exécution réelle, après tout
# changement du script (règle : ne jamais déployer un changement d'outil de banc avant de l'avoir
# qualifié ; `sh -n` ne suffit pas — le 25 novembre, un guillemet mal placé dans `run_logged` a
# rendu « Issue inconnue » tout contrôle pendant une heure).
# Vérifie le prévol et exécute un contrôle sur une source déjà transférée.
# Le journal doit identifier un commit Git et contenir un seul marqueur terminal à 0.
# Usage : bench-qualify.sh <conteneur> <étiquette-de-source>
set -eu
[ "$#" -eq 2 ] || { printf 'Usage bench-qualify.sh <conteneur> <étiquette-de-source>\n' >&2; exit 2; }
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
git_common=$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)
repo=$(dirname -- "$git_common")
bench_dir=$here
logs=${UNLEASH_BENCH_LOG_DIR:-$repo/.claude/evidence/bench/qualify}
mkdir -p "$logs"
bench=$1
label=$2
log=$logs/qualify-$label-$(date -u +%Y%m%dT%H%M%SZ).log

sh -n "$bench_dir/bench.sh" || { printf 'Erreur de syntaxe du banc.\n' >&2; exit 2; }
fingerprint=$(shasum -a 256 "$bench_dir/bench.sh")
printf 'Empreinte du banc %.16s\n' "$fingerprint"
sh "$bench_dir/bench.sh" preflight "$bench" || exit 3
code=0
UNLEASH_BENCH_SOURCE_LABEL=$label sh "$bench_dir/bench.sh" run "$bench" "$label-qualify" "$log" 120 \
    /bin/sh -eu -c 'version=$(cargo +1.94.1 --version); printf "qualifié : %s\n" "$version"' || code=$?
printf 'contrôle : code %s, journal %s\n' "$code" "$log"
[ "$code" -eq 0 ] || { printf 'Échec de la commande invitée.\n' >&2; exit 4; }
IFS= read -r header < "$log" || { printf 'En-tête de révision absent.\n' >&2; exit 4; }
prefix="source /work/src-$label commit="
commit=${header#"$prefix"}
if [ "$commit" = "$header" ] ||
    ! verified=$(git -C "$here" rev-parse --verify --end-of-options "$commit^{commit}" 2>/dev/null) ||
    [ "$commit" != "$verified" ]; then
    printf 'En-tête sans commit Git vérifiable.\n' >&2
    exit 4
fi
grep -q '^qualifié : cargo ' "$log" || { printf 'Version Cargo absente du journal.\n' >&2; exit 4; }
markers=$(grep -c '^__UNLEASH_BENCH_TERMINAL__ ' "$log" || :)
if [ "$markers" -ne 1 ] || ! grep -Fqx "__UNLEASH_BENCH_TERMINAL__ $label-qualify 0" "$log"; then
    printf 'Marqueur terminal absent, ambigu ou en échec.\n' >&2
    exit 4
fi
[ "$(shasum -a 256 "$bench_dir/bench.sh")" = "$fingerprint" ] ||
    { printf 'Le script du banc a changé pendant le contrôle.\n' >&2; exit 4; }
printf 'QUALIFIÉ : %.16s, source %s\n' "$fingerprint" "$commit"
