#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Modèle d'invocation planifiée externe (cron / systemd timer) conforme à Q-21 V1.
# Exemple crontab (tous les jours à 02h00) :
#   0 2 * * * DATA_ROOT=$HOME/.unleash-dev /chemin/vers/run_scheduled_cli.sh <PROJECT_ID> <MISSION_ID> <AV_ID> <AV_DIGEST> <DR_ID> <SCOPE_REF_JSON>

set -eu

if [ "$#" -lt 6 ]; then
    echo "Usage (appel non interactif cron/systemd) : $0 <PROJECT_ID> <MISSION_ID> <AV_ID> <AV_DIGEST> <DR_ID> <SCOPE_REF_JSON>" >&2
    exit 2
fi

PROJECT_ID="$1"
MISSION_ID="$2"
AV_ID="$3"
AV_DIGEST="$4"
DR_ID="$5"
SCOPE_REF_JSON="$6"

UNLEASH_BIN="${UNLEASH_BIN:-unleash}"
SOCKET_OPT=""
if [ -n "${UNLEASH_SOCKET_PATH:-}" ]; then
    SOCKET_OPT="--socket $UNLEASH_SOCKET_PATH"
fi

RUN_UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')
PAYLOAD_FILE=$(mktemp)
trap 'rm -f "$PAYLOAD_FILE"' EXIT

python3 - "$MISSION_ID" "$AV_ID" "$AV_DIGEST" "$DR_ID" "$SCOPE_REF_JSON" "$PAYLOAD_FILE" <<'PY'
import json, sys
from pathlib import Path

doc = {
    "mission_id": sys.argv[1],
    "scope_ref": json.loads(sys.argv[5]),
    "source": {
        "kind": "automation_version",
        "id": sys.argv[2],
        "version": 1,
        "digest": sys.argv[3],
        "automation_mode": "replay",
        "data_revision_ref": sys.argv[4],
    },
    "purpose": "operational",
    "selection_reason": "Déclenchement planifié OS externe (Q-21)",
}
Path(sys.argv[6]).write_text(json.dumps(doc), encoding="utf-8")
PY

# shellcheck disable=SC2086
$UNLEASH_BIN $SOCKET_OPT --json op command CreateRun \
    --project "$PROJECT_ID" \
    --aggregate "$RUN_UUID" \
    --expected-revision 0 \
    --payload "@$PAYLOAD_FILE" >/dev/null

EMPTY_FILE=$(mktemp)
echo '{}' >"$EMPTY_FILE"
trap 'rm -f "$PAYLOAD_FILE" "$EMPTY_FILE"' EXIT

# shellcheck disable=SC2086
$UNLEASH_BIN $SOCKET_OPT --json op command StartRun \
    --project "$PROJECT_ID" \
    --aggregate "$RUN_UUID" \
    --expected-revision 1 \
    --payload "@$EMPTY_FILE"
