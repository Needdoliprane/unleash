#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Point d'entrée unique 1-commande pour réinitialiser proprement les données
# applicatives Unleash, amorcer un jeu de données réaliste, pré-authentifier
# les contextes Playwright et filmer l'ensemble des vidéos de démonstration :
#   Clean -> Seed -> Auth storageState -> Record -> Export -> Zero-Leak Check
#
# Garde-fou strict : `--reset-compose` ne réinitialise QUE les volumes
# applicatifs Unleash (`unleash_data`, `unleash_a_data`, `unleash_b_data`) et
# ne touche JAMAIS `ovtp_ops_pg_data` ni les autres stacks (`aifm`, `hector`, `ai-guard`).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

if [[ -f "${REPO_ROOT}/tools/bench/env.sh" ]]; then
  # Charge les caches uniques hôte (Rust + GUI SSD APFS + pnpm-store)
  # shellcheck disable=SC1091
  . "${REPO_ROOT}/tools/bench/env.sh"
fi

usage() {
  cat <<'EOF'
Usage: tools/e2e/run-demo-suite.sh [OPTIONS]

Enchaîne : Clean -> Seed -> Auth storageState -> Record -> Export -> Zero-Leak Check.

Options :
  --reset-compose       Purge uniquement les volumes applicatifs Unleash Compose
                        (unleash_data, unleash_a_data, unleash_b_data) et relance
                        les stacks Unleash locales SANS JAMAIS toucher ovtp_ops_pg_data.
  --only PATTERN        Filtre Playwright (-g) sur un sous-ensemble (ex: level-4 ou 08-).
  --skip-build          Réutilise apps/gui-renderer/dist sans relancer pnpm build.
  --skip-playwright     Exécute uniquement Clean -> Seed -> Auth -> Preflight LLM réels.
  --seed-only           Alias de --skip-playwright.
  --bins-dir DIR        Répertoire des binaires natifs (unleashd, unleash, unleash-process-host).
  --help                Affiche cette aide.
EOF
}

PY_ARGS=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --seed-only)
      PY_ARGS+=("--skip-playwright")
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      PY_ARGS+=("$1")
      shift
      ;;
  esac
done

echo "[unleash-demos] Dépôt : ${REPO_ROOT}"
echo "[unleash-demos] Cache GUI : ${UNLEASH_HOST_GUI_WORK_DIR:-/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer}"
echo "[unleash-demos] Pipeline : Clean -> Seed -> Auth storageState -> Record -> Export -> Zero-Leak Check"

exec python3 -B "${REPO_ROOT}/tools/e2e/run_demo_suite.py" "${PY_ARGS[@]+"${PY_ARGS[@]}"}"
