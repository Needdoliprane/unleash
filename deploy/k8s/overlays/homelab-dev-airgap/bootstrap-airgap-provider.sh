#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Amorçage idempotent du profil fournisseur souverain airgap (`NVIDIA-Nemotron-3.5-Bolt-E2B-2GB`)
# et des réglages initiaux (compte budgétaire global 0 USD + profil chat par défaut) dans `unleashd`.
# Zéro secret dans ce script ni dans les fichiers JSON montés (`INV-052`).
set -eu

SOCK="/run/unleash-rdv/rdv/daemon.sock"
BIN="/usr/local/bin/unleash"
PROFILE_ID="a17a8800-0000-4000-8000-000000000001"
PROVIDER_FILE="/etc/unleash-airgap/provider-nemotron.json"
SETTINGS_FILE="/etc/unleash-airgap/settings-airgap.json"

i=0
while [ "$i" -lt 150 ]; do
  if [ -S "$SOCK" ] && "$BIN" --socket "$SOCK" --timeout-ms 2000 status >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
  i=$((i + 1))
done

"$BIN" --socket "$SOCK" --timeout-ms 2000 status >/dev/null

if ! "$BIN" --socket "$SOCK" --timeout-ms 5000 provider show \
  --profile-id "$PROFILE_ID" --profile-version 1 >/dev/null 2>&1; then
  "$BIN" --socket "$SOCK" --timeout-ms 10000 provider set \
    --profile-id "$PROFILE_ID" \
    --file "$PROVIDER_FILE" \
    --expected-revision 0 >/dev/null
fi

STATUS_JSON="$("$BIN" --socket "$SOCK" --timeout-ms 5000 op query GetDaemonStatus)"
AUTH_GEN="$(printf '%s' "$STATUS_JSON" | tr -d '\n ' | sed -n 's/.*"authority_generation":"\([0-9a-f-]*\)".*/\1/p')"
if [ -z "$AUTH_GEN" ]; then
  echo "bootstrap-airgap-provider: authority_generation absent de GetDaemonStatus" >&2
  exit 1
fi

# Appliqué systématiquement de façon idempotente à expected_revision=0 afin de rattraper
# un éventuel échec partiel entre provider set et SetSettings sans écraser une révision
# ultérieure (code 4 = RevisionConflict).
ERR_OUT=""
rc=0
ERR_OUT="$("$BIN" --socket "$SOCK" --timeout-ms 10000 op command SetSettings \
  --aggregate "$AUTH_GEN" \
  --expected-revision 0 \
  --payload "@${SETTINGS_FILE}" 2>&1 >/dev/null)" || rc=$?
if [ "$rc" -ne 0 ] && [ "$rc" -ne 4 ]; then
  printf 'bootstrap-airgap-provider: SetSettings a échoué (rc=%s): %s\n' "$rc" "$ERR_OUT" >&2
  exit "$rc"
fi
