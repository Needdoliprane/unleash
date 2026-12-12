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

RUN_UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')
PAYLOAD_FILE=$(mktemp)
EMPTY_FILE=$(mktemp)
echo '{}' >"$EMPTY_FILE"
trap 'rm -f "$PAYLOAD_FILE" "$EMPTY_FILE"' EXIT

AUTOMATION_VERSION="${AUTOMATION_VERSION:-1}"
python3 - "$MISSION_ID" "$AV_ID" "$AV_DIGEST" "$DR_ID" "$SCOPE_REF_JSON" "$PAYLOAD_FILE" "$AUTOMATION_VERSION" <<'PY'
import json, sys
from pathlib import Path

version = int(sys.argv[7])
if version < 1:
    raise SystemExit("AUTOMATION_VERSION doit être >= 1")

doc = {
    "mission_id": sys.argv[1],
    "scope_ref": json.loads(sys.argv[5]),
    "source": {
        "kind": "automation_version",
        "id": sys.argv[2],
        "version": version,
        "digest": sys.argv[3],
        "automation_mode": "replay",
        "data_revision_ref": sys.argv[4],
    },
    "purpose": "operational",
    "selection_reason": "Déclenchement planifié OS externe (Q-21)",
}
Path(sys.argv[6]).write_text(json.dumps(doc), encoding="utf-8")
PY

if [ -n "${UNLEASH_SOCKET_PATH:-}" ]; then
    set -- --socket "$UNLEASH_SOCKET_PATH"
elif [ -n "${DATA_ROOT:-}" ]; then
    set -- --socket "${DATA_ROOT%/}/rendezvous/unleashd.sock"
else
    set --
fi

"$UNLEASH_BIN" "$@" --json op command CreateRun \
    --project "$PROJECT_ID" \
    --aggregate "$RUN_UUID" \
    --expected-revision 0 \
    --payload "@$PAYLOAD_FILE" >/dev/null

"$UNLEASH_BIN" "$@" --json op command StartRun \
    --project "$PROJECT_ID" \
    --aggregate "$RUN_UUID" \
    --expected-revision 1 \
    --payload "@$EMPTY_FILE"
