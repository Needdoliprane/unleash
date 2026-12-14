#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Fonctions POSIX partagées par les scripts tools/make/*.sh.

set -eu
export PYTHONDONTWRITEBYTECODE=1

# Résout la racine du dépôt à partir du script appelant ou de UNLEASH_REPO_ROOT.
if [ -z "${REPO_ROOT:-}" ]; then
    SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
    REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
fi
export REPO_ROOT

# Charge automatiquement la configuration des caches locaux si présente (tools/bench/env.sh).
# Ne définit rien en dur et reste 100 % portable sur Linux/macOS sans env.sh.
if [ -f "$REPO_ROOT/tools/bench/env.sh" ]; then
    UNLEASH_ENV_QUIET=1 . "$REPO_ROOT/tools/bench/env.sh" >/dev/null 2>&1 || true
fi

MAIN_CHECKOUT_DIR="$REPO_ROOT"
if GIT_COMMON=$(git -C "$REPO_ROOT" rev-parse --git-common-dir 2>/dev/null); then
    case "$GIT_COMMON" in
        /*) ;;
        *) GIT_COMMON="$REPO_ROOT/$GIT_COMMON" ;;
    esac
    GIT_COMMON_PARENT=$(CDPATH= cd -- "$(dirname -- "$GIT_COMMON")" && pwd)
    if [ -d "$GIT_COMMON_PARENT" ]; then
        MAIN_CHECKOUT_DIR="$GIT_COMMON_PARENT"
    fi
fi

PROFILE="${PROFILE:-debug}"
WEB_PORT="${WEB_PORT:-7432}"
DOCKER_WEB_PORT="${DOCKER_WEB_PORT:-17433}"
if [ -z "${OVTP_OPS_DIR:-}" ] || [ ! -d "$OVTP_OPS_DIR" ]; then
    if [ -d "$MAIN_CHECKOUT_DIR/../ovtp-ops" ]; then
        OVTP_OPS_DIR="$MAIN_CHECKOUT_DIR/../ovtp-ops"
    else
        OVTP_OPS_DIR="${OVTP_OPS_DIR:-$MAIN_CHECKOUT_DIR/../ovtp-ops}"
    fi
fi
if [ -z "${AI_GUARD_DIR:-}" ] || [ ! -d "$AI_GUARD_DIR" ]; then
    if [ -d "$MAIN_CHECKOUT_DIR/../ai-guard" ]; then
        AI_GUARD_DIR="$MAIN_CHECKOUT_DIR/../ai-guard"
    else
        AI_GUARD_DIR="${AI_GUARD_DIR:-$MAIN_CHECKOUT_DIR/../ai-guard}"
    fi
fi

# Normalise DATA_ROOT en chemin absolu (obligatoire pour `unleash dev seed`).
RAW_DATA_ROOT="${DATA_ROOT:-${HOME}/.unleash-dev}"
DATA_ROOT=$(python3 -c 'import os, sys; print(os.path.abspath(os.path.expanduser(sys.argv[1])))' "$RAW_DATA_ROOT")
export DATA_ROOT

RUNTIME_DIR="$DATA_ROOT/runtime"
RDV_DIR="$RUNTIME_DIR/rdv"
SEED_RDV_DIR="$RUNTIME_DIR/seed-rdv"
SOCKET_PATH="$RDV_DIR/daemon.sock"
DAEMON_PID_FILE="$RUNTIME_DIR/unleashd.pid"
WEB_PID_FILE="$RUNTIME_DIR/unleash-web.pid"
DAEMON_LOG="$RUNTIME_DIR/unleashd.log"
WEB_LOG="$RUNTIME_DIR/unleash-web.log"
# OPUS-024 : jeton de lancement du mode none loopback (0600 dans RUNTIME_DIR 0700).
WEB_LAUNCH_TOKEN_FILE="$RUNTIME_DIR/unleash-web.launch-token"

EFFECTIVE_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
BIN_DIR="$EFFECTIVE_TARGET_DIR/$PROFILE"
DIST_DIR="$REPO_ROOT/apps/gui-renderer/dist"

export PROFILE WEB_PORT DOCKER_WEB_PORT OVTP_OPS_DIR AI_GUARD_DIR
export RUNTIME_DIR RDV_DIR SEED_RDV_DIR SOCKET_PATH
export DAEMON_PID_FILE WEB_PID_FILE DAEMON_LOG WEB_LOG WEB_LAUNCH_TOKEN_FILE
export EFFECTIVE_TARGET_DIR BIN_DIR DIST_DIR

ensure_runtime_dirs() {
    mkdir -p "$DATA_ROOT" "$RUNTIME_DIR" "$RDV_DIR" "$SEED_RDV_DIR"
    chmod 0700 "$DATA_ROOT" "$RUNTIME_DIR" "$RDV_DIR" "$SEED_RDV_DIR"
}

is_pid_running() {
    pid_file="$1"
    expected_substr="$2"
    if [ ! -f "$pid_file" ]; then
        return 1
    fi
    pid=$(cat "$pid_file" 2>/dev/null || true)
    case "$pid" in
        ''|*[!0-9]*) return 1 ;;
    esac
    if ! kill -0 "$pid" 2>/dev/null; then
        return 1
    fi
    cmdline=$(ps -p "$pid" -o command= 2>/dev/null || true)
    case "$cmdline" in
        *"$expected_substr"*) return 0 ;;
        *) return 1 ;;
    esac
}

stop_pid_file() {
    pid_file="$1"
    expected_substr="$2"
    label="$3"
    if [ ! -f "$pid_file" ]; then
        return 0
    fi
    pid=$(cat "$pid_file" 2>/dev/null || true)
    case "$pid" in
        ''|*[!0-9]*)
            rm -f "$pid_file"
            return 0
            ;;
    esac
    if kill -0 "$pid" 2>/dev/null; then
        cmdline=$(ps -p "$pid" -o command= 2>/dev/null || true)
        case "$cmdline" in
            *"$expected_substr"*)
                kill -TERM "$pid" 2>/dev/null || true
                i=0
                while [ "$i" -lt 25 ]; do
                    if ! kill -0 "$pid" 2>/dev/null; then
                        break
                    fi
                    sleep 0.2
                    i=$((i + 1))
                done
                if kill -0 "$pid" 2>/dev/null; then
                    kill -KILL "$pid" 2>/dev/null || true
                    j=0
                    while [ "$j" -lt 10 ]; do
                        if ! kill -0 "$pid" 2>/dev/null; then
                            break
                        fi
                        sleep 0.2
                        j=$((j + 1))
                    done
                fi
                if kill -0 "$pid" 2>/dev/null; then
                    echo "[down] ERREUR : $label (PID $pid) toujours actif après SIGKILL ; fichier PID conservé." >&2
                    return 1
                fi
                echo "[down] $label arrêté (PID $pid)"
                ;;
            *)
                echo "[down] AVERTISSEMENT : PID $pid ne correspond pas à $expected_substr ; non tué." >&2
                return 1
                ;;
        esac
    fi
    rm -f "$pid_file"
}

port_is_listening() {
    port="$1"
    python3 - "$port" <<'PY'
import socket, sys
port = int(sys.argv[1])
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.settimeout(0.5)
rc = s.connect_ex(("127.0.0.1", port))
s.close()
sys.exit(0 if rc == 0 else 1)
PY
}

web_status_ok() {
    port="$1"
    python3 - "$port" <<'PY'
import sys, urllib.request
port = int(sys.argv[1])
try:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/v1/auth/status", timeout=1.5) as resp:
        sys.exit(0 if resp.status == 200 else 1)
except Exception:
    sys.exit(1)
PY
}

web_launch_url() {
    if [ -s "$WEB_LAUNCH_TOKEN_FILE" ]; then
        printf 'http://127.0.0.1:%s/#unleash_launch=%s\n' "$WEB_PORT" "$(cat "$WEB_LAUNCH_TOKEN_FILE")"
    else
        printf 'http://127.0.0.1:%s\n' "$WEB_PORT"
    fi
}

wait_for_web_ok() {
    port="$1"
    max_attempts="${2:-40}"
    i=0
    while [ "$i" -lt "$max_attempts" ]; do
        if web_status_ok "$port"; then
            return 0
        fi
        sleep 0.25
        i=$((i + 1))
    done
    return 1
}

daemon_health_ok() {
    if [ ! -S "$SOCKET_PATH" ] || [ ! -x "$BIN_DIR/unleash" ]; then
        return 1
    fi
    "$BIN_DIR/unleash" --socket "$SOCKET_PATH" --json health >/dev/null 2>&1
}

require_binaries() {
    missing=0
    for b in unleashd unleash; do
        if [ ! -x "$BIN_DIR/$b" ]; then
            missing=1
        fi
    done
    if [ "$missing" -ne 0 ]; then
        echo "[build] Binaires absents dans $BIN_DIR — exécution automatique de tools/make/build.sh..."
        "$REPO_ROOT/tools/make/build.sh" binaries
    fi
}

require_dist() {
    if [ ! -f "$DIST_DIR/index.html" ]; then
        echo "[build] Assets UI absents dans $DIST_DIR — exécution automatique de tools/make/build.sh..."
        "$REPO_ROOT/tools/make/build.sh" gui
    fi
}

run_with_timeout() {
    secs="$1"
    shift
    python3 - "$secs" "$@" <<'PY'
import subprocess, sys
timeout_s = float(sys.argv[1])
cmd = sys.argv[2:]
try:
    proc = subprocess.run(cmd, timeout=timeout_s, check=False)
    sys.exit(proc.returncode)
except subprocess.TimeoutExpired:
    sys.exit(124)
PY
}
