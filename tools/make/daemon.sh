#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Orchestration du cycle de vie local : seed, up, up-tui, quickstart, status, logs, backup, down, down-all, reset.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$SCRIPT_DIR/common.sh"

ACTION="${1:-}"
shift || true

start_daemon_bg() {
    ensure_runtime_dirs
    : >"$DATA_ROOT/.unleash-make-root"
    require_binaries

    if is_pid_running "$DAEMON_PID_FILE" "unleashd" && daemon_health_ok; then
        echo "[daemon] Déjà actif (PID $(cat "$DAEMON_PID_FILE"), socket $SOCKET_PATH)"
        return 0
    fi
    rm -f "$DAEMON_PID_FILE"
    if [ -S "$SOCKET_PATH" ] && daemon_health_ok; then
        echo "[daemon] Socket actif détecté sur $SOCKET_PATH"
        return 0
    fi

    echo "[daemon] Démarrage d'unleashd (DATA_ROOT=$DATA_ROOT)..."
    nohup "$BIN_DIR/unleashd" \
        --data-root "$DATA_ROOT" \
        --rendezvous-dir "$RDV_DIR" \
        --foreground >"$DAEMON_LOG" 2>&1 &
    d_pid=$!
    echo "$d_pid" >"$DAEMON_PID_FILE"

    i=0
    while [ "$i" -lt 40 ]; do
        if ! kill -0 "$d_pid" 2>/dev/null; then
            echo "[daemon] Échec au démarrage. Dernières lignes de $DAEMON_LOG :" >&2
            tail -n 30 "$DAEMON_LOG" >&2 || true
            rm -f "$DAEMON_PID_FILE"
            exit 1
        fi
        if daemon_health_ok; then
            echo "[daemon] Prêt (PID $d_pid, socket $SOCKET_PATH)"
            return 0
        fi
        sleep 0.25
        i=$((i + 1))
    done
    echo "[daemon] Timeout d'attente de santé sur $SOCKET_PATH. Voir $DAEMON_LOG" >&2
    exit 1
}

start_web_bg() {
    ensure_runtime_dirs
    require_binaries
    require_dist

    if is_pid_running "$WEB_PID_FILE" "unleash" && web_status_ok "$WEB_PORT"; then
        echo "[web] Déjà actif (PID $(cat "$WEB_PID_FILE")) → $(web_launch_url)"
        return 0
    fi
    rm -f "$WEB_PID_FILE" "$WEB_LAUNCH_TOKEN_FILE"

    if port_is_listening "$WEB_PORT"; then
        echo "[web] ERREUR : le port 127.0.0.1:$WEB_PORT est déjà utilisé par un autre processus." >&2
        echo "  → Choisissez un autre port : make quickstart WEB_PORT=7442" >&2
        echo "  → Ou inspectez le processus : lsof -nP -iTCP:$WEB_PORT -sTCP:LISTEN" >&2
        exit 1
    fi

    SERVE_DIST_DIR="$DIST_DIR"
    case "$SERVE_DIST_DIR" in
        */.claude/*)
            # REQ-CORE-008 interdit tout chemin runtime sous `.claude/` (ex. lors d'une exécution depuis `.claude/worktrees/...`).
            SERVE_DIST_DIR="$RUNTIME_DIR/dist"
            rm -rf "$SERVE_DIST_DIR"
            mkdir -p "$SERVE_DIST_DIR"
            cp -R "$DIST_DIR"/. "$SERVE_DIST_DIR"/
            ;;
    esac

    echo "[web] Démarrage d'unleash web serve sur http://127.0.0.1:$WEB_PORT..."
    nohup "$BIN_DIR/unleash" --socket "$SOCKET_PATH" web serve \
        --listen "127.0.0.1:$WEB_PORT" \
        --auth-mode none \
        --launch-token-file "$WEB_LAUNCH_TOKEN_FILE" \
        --dist-dir "$SERVE_DIST_DIR" >"$WEB_LOG" 2>&1 &
    w_pid=$!
    echo "$w_pid" >"$WEB_PID_FILE"

    if wait_for_web_ok "$WEB_PORT" 40; then
        echo "[web] Prêt (PID $w_pid) → $(web_launch_url)"
    else
        echo "[web] Échec au démarrage sur 127.0.0.1:$WEB_PORT. Dernières lignes de $WEB_LOG :" >&2
        tail -n 30 "$WEB_LOG" >&2 || true
        stop_pid_file "$WEB_PID_FILE" "unleash" "unleash-web"
        exit 1
    fi
}

cmd_seed() {
    require_binaries

    if [ "${RESET:-0}" = "1" ]; then
        echo "[seed] Réinitialisation demandée (RESET=1) pour DATA_ROOT=$DATA_ROOT..."
        check_reset_target
        cmd_down
        SEED_TMP=$(mktemp -d)
        chmod 0700 "$SEED_TMP"
        "$BIN_DIR/unleash" dev seed \
            --data-root "$DATA_ROOT" \
            --rendezvous-dir "$SEED_TMP" \
            --daemon-bin "$BIN_DIR/unleashd" \
            --reset \
            --json >/dev/null
        rm -rf "$SEED_TMP"
        ensure_runtime_dirs
        echo "[seed] Base réamorcée dans $DATA_ROOT"
        return 0
    fi

    if [ -f "$DATA_ROOT/unleash-authority.db" ]; then
        echo "[seed] Base SQLite déjà amorcée ($DATA_ROOT/unleash-authority.db)."
        ensure_runtime_dirs
        return 0
    fi

    # Si un répertoire runtime/ vide existe sans base SQLite (ex. tentative avortée), nettoie-le avant `unleash dev seed`.
    if [ -d "$RUNTIME_DIR" ] && [ ! -f "$DATA_ROOT/unleash-authority.db" ]; then
        rm -rf "$RUNTIME_DIR"
    fi
    if [ -d "$DATA_ROOT" ] && [ -z "$(ls -A "$DATA_ROOT" 2>/dev/null || true)" ]; then
        rmdir "$DATA_ROOT" 2>/dev/null || true
    fi

    SEED_TMP=$(mktemp -d)
    chmod 0700 "$SEED_TMP"
    echo "[seed] Amorçage idempotent dans $DATA_ROOT..."
    "$BIN_DIR/unleash" dev seed \
        --data-root "$DATA_ROOT" \
        --rendezvous-dir "$SEED_TMP" \
        --daemon-bin "$BIN_DIR/unleashd" \
        --json >/dev/null
    rm -rf "$SEED_TMP"
    ensure_runtime_dirs
    echo "[seed] Base prête : $DATA_ROOT/unleash-authority.db"
}

cmd_up() {
    start_daemon_bg
    start_web_bg
    echo "[up] Stack locale active :"
    echo "  Web UI : $(web_launch_url)"
    echo "  Socket : $SOCKET_PATH"
}

cmd_up_tui() {
    start_daemon_bg
    exec "$BIN_DIR/unleash" --socket "$SOCKET_PATH" tui
}

cmd_quickstart() {
    t0=$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')
    if [ "${REBUILD:-0}" = "1" ]; then
        cmd_down >/dev/null 2>&1 || true
    fi
    if [ "${REBUILD:-0}" = "1" ] || [ ! -x "$BIN_DIR/unleashd" ] || [ ! -x "$BIN_DIR/unleash" ] || [ ! -f "$DIST_DIR/index.html" ]; then
        "$REPO_ROOT/tools/make/build.sh" all
    fi

    if [ ! -f "$DATA_ROOT/unleash-authority.db" ] || [ "${RESET:-0}" = "1" ]; then
        cmd_seed
    else
        echo "[quickstart] Base existante détectée ($DATA_ROOT/unleash-authority.db), amorçage conservé."
    fi

    start_daemon_bg
    start_web_bg

    echo "[quickstart] Smoke check rapide..."
    "$BIN_DIR/unleash" --socket "$SOCKET_PATH" --json status >/dev/null
    "$BIN_DIR/unleash" --socket "$SOCKET_PATH" --json project list >/dev/null
    python3 - "$WEB_PORT" "$WEB_LAUNCH_TOKEN_FILE" <<'PY'
import json, sys, urllib.request
port, tok = int(sys.argv[1]), open(sys.argv[2], encoding="utf-8").read().strip()
req = urllib.request.Request(f"http://127.0.0.1:{port}/api/v1/auth/status", headers={"Authorization": f"Bearer {tok}"})
with urllib.request.urlopen(req, timeout=3) as r:
    body = json.loads(r.read().decode("utf-8"))
    assert r.status == 200 and body.get("authenticated") is True, body.get("auth_mode")
PY
    dt=$(python3 -c 'import sys, time; print(f"{time.monotonic() - float(sys.argv[1]):.2f}")' "$t0")

    cat <<EOF

+-------------------------------------------------------------------------+
| OVPT Unleash — Prêt en ${dt}s !                                         |
+-------------------------------------------------------------------------+
| Navigateur (Web UI) : $(web_launch_url)
| Socket Daemon       : ${SOCKET_PATH}
| Logs                : ${RUNTIME_DIR}/unleashd.log & unleash-web.log
+-------------------------------------------------------------------------+
| 3 prochaines commandes conseillées :                                    |
|   1. make demo           # Crée projet + mission + exécute un workflow  |
|   2. make up-tui         # Ouvre la TUI terminal en parité complète     |
|   3. make test-quick     # Vérifie santé, workflow & sauvegarde (<30s)  |
+-------------------------------------------------------------------------+
EOF
}

cmd_status() {
    echo "=== État OVPT Unleash ==="
    echo "  DATA_ROOT : $DATA_ROOT"
    if is_pid_running "$DAEMON_PID_FILE" "unleashd" && daemon_health_ok; then
        echo "  unleashd  : ACTIF (PID $(cat "$DAEMON_PID_FILE"), socket $SOCKET_PATH)"
    elif [ -S "$SOCKET_PATH" ] && daemon_health_ok; then
        echo "  unleashd  : ACTIF (socket $SOCKET_PATH)"
    else
        echo "  unleashd  : ARRÊTÉ"
    fi

    if web_status_ok "$WEB_PORT"; then
        pid_note=""
        if is_pid_running "$WEB_PID_FILE" "unleash"; then
            pid_note="PID $(cat "$WEB_PID_FILE"), "
        fi
        echo "  unleash-web : ACTIF (${pid_note}http://127.0.0.1:$WEB_PORT)"
    else
        echo "  unleash-web : ARRÊTÉ (port cible $WEB_PORT)"
    fi

    if command -v docker >/dev/null 2>&1; then
        echo "  Compose local ($DOCKER_WEB_PORT) :"
        set +e
        compose_ps=$(run_with_timeout 4 docker compose -f "$REPO_ROOT/deploy/web/compose.local.yaml" -p unleash-local ps --format "    {{.Name}}: {{.State}} {{.Ports}}" 2>/dev/null)
        rc=$?
        set -e
        if [ "$rc" -eq 124 ]; then
            echo "    (Docker CLI occupé/indisponible — timeout 4s)"
        elif [ -n "$compose_ps" ]; then
            printf '%s\n' "$compose_ps"
        else
            echo "    (aucun conteneur actif)"
        fi
    fi
}

cmd_logs() {
    svc="${SERVICE:-all}"
    case "$svc" in
        unleashd)
            [ -f "$DAEMON_LOG" ] && tail -n 80 "$DAEMON_LOG" || echo "Aucun log daemon : $DAEMON_LOG"
            ;;
        unleash-web)
            [ -f "$WEB_LOG" ] && tail -n 80 "$WEB_LOG" || echo "Aucun log web : $WEB_LOG"
            ;;
        compose)
            docker compose -f "$REPO_ROOT/deploy/web/compose.local.yaml" -p unleash-local logs --tail=80
            ;;
        all)
            echo "--- unleashd ($DAEMON_LOG) ---"
            [ -f "$DAEMON_LOG" ] && tail -n 40 "$DAEMON_LOG" || echo "(absent)"
            echo "--- unleash-web ($WEB_LOG) ---"
            [ -f "$WEB_LOG" ] && tail -n 40 "$WEB_LOG" || echo "(absent)"
            ;;
        *)
            echo "SERVICE inconnu '$svc' (attendu : all | unleashd | unleash-web | compose)" >&2
            exit 2
            ;;
    esac
}

cmd_backup() {
    require_binaries
    if ! daemon_health_ok; then
        echo "[backup] Erreur : daemon arrêté sur $SOCKET_PATH. Lancez \`make up\` ou \`make quickstart\` d'abord." >&2
        exit 1
    fi
    "$BIN_DIR/unleash" --socket "$SOCKET_PATH" --json backup request
}

cmd_down() {
    stop_pid_file "$WEB_PID_FILE" "unleash" "unleash-web"
    rm -f "$WEB_LAUNCH_TOKEN_FILE"
    if [ -S "$SOCKET_PATH" ] && [ -x "$BIN_DIR/unleash" ]; then
        "$BIN_DIR/unleash" --socket "$SOCKET_PATH" daemon stop >/dev/null 2>&1 || true
        i=0
        while [ "$i" -lt 25 ]; do
            if [ -f "$DAEMON_PID_FILE" ]; then
                pid=$(cat "$DAEMON_PID_FILE" 2>/dev/null || true)
                if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
                    break
                fi
            elif [ ! -S "$SOCKET_PATH" ]; then
                break
            fi
            sleep 0.2
            i=$((i + 1))
        done
    fi
    if ! stop_pid_file "$DAEMON_PID_FILE" "unleashd" "unleashd"; then
        echo "[down] ERREUR : unleashd n'a pas confirmé son arrêt ; socket conservé ($SOCKET_PATH)." >&2
        return 1
    fi
    rm -f "$SOCKET_PATH"
    echo "[down] Arrêt local propre terminé (aucun processus résiduel)."
}

cmd_down_all() {
    cmd_down
    if command -v docker >/dev/null 2>&1; then
        if ! run_with_timeout 15 docker compose -f "$REPO_ROOT/deploy/web/compose.local.yaml" -p unleash-local down --remove-orphans >/dev/null 2>&1; then
            if docker ps --filter "label=com.docker.compose.project=unleash-local" -q 2>/dev/null | grep -q .; then
                echo "[down-all] ERREUR : des conteneurs unleash-local restent actifs après docker compose down." >&2
                return 1
            fi
        fi
        echo "[down-all] Conteneurs locaux deploy/web/compose.local.yaml arrêtés (données conservées)."
    fi
}

check_reset_target() {
    python3 - "$DATA_ROOT" "$REPO_ROOT" "$HOME" <<'PY'
import os, sys
from pathlib import Path
raw_target, raw_repo, raw_home = sys.argv[1:4]
targets = {os.path.abspath(raw_target), os.path.realpath(raw_target)}
repos = {os.path.abspath(raw_repo), os.path.realpath(raw_repo)}
homes = {os.path.abspath(raw_home), os.path.realpath(raw_home)}

forbidden_exact = {
    "/", "/tmp", "/private/tmp", "/var", "/private/var", "/etc", "/private/etc",
    "/Users", "/Volumes", "/home", "/usr", "/bin", "/sbin", "/opt",
    "/System", "/Applications", "/Library",
    *homes, *repos, *(os.path.dirname(h) for h in homes),
}
forbidden_prefixes = (
    "/System/", "/usr/", "/bin/", "/sbin/", "/etc/", "/private/etc/",
    "/Library/", "/Applications/",
    *(r + os.sep for r in repos),
)
for t in targets:
    if (
        t in forbidden_exact
        or len(t) < 8
        or any(t.startswith(p) for p in forbidden_prefixes)
    ):
        sys.stderr.write(f"[reset] REFUS de sécurité : DATA_ROOT dangereux '{t}'.\n")
        sys.exit(2)
    if "ovtp_ops_pg_data" in t or "ovtp-ops" in os.path.basename(t):
        sys.stderr.write(f"[reset] REFUS : chemin protégé '{t}'.\n")
        sys.exit(2)

# CDX-UNL-033 + REQ-PERSIST-005: refuser tout lien symbolique et tout répertoire existant non vide
# dépourvu de marqueur d'appartenance Unleash.
target_path = Path(os.path.abspath(raw_target))
if target_path.is_symlink() or (target_path / "runtime").is_symlink():
    sys.stderr.write(f"[reset] REFUS : lien symbolique interdit '{target_path}'.\n")
    sys.exit(2)
if target_path.exists():
    if any(target_path.iterdir()):
        has_marker = (
            (target_path / "dev-seed" / "seed.json").is_file()
            or (target_path / "unleash-authority.db").is_file()
            or (target_path / ".unleash-make-root").is_file()
        )
        if not has_marker:
            sys.stderr.write(
                f"[reset] REFUS : répertoire non marqué Unleash '{target_path}' "
                "(attendu dev-seed/seed.json, unleash-authority.db ou .unleash-make-root).\n"
            )
            sys.exit(2)
PY
}

cmd_reset() {
    if [ "${CONFIRM:-0}" != "1" ]; then
        echo "[reset] REFUS : confirmez explicitement avec \`make reset CONFIRM=1\`." >&2
        echo "  Cible qui serait purgée : $DATA_ROOT (+ volumes Docker locaux unleash-local uniquement)" >&2
        exit 2
    fi

    check_reset_target

    cmd_down
    if command -v docker >/dev/null 2>&1; then
        if ! run_with_timeout 15 docker compose -f "$REPO_ROOT/deploy/web/compose.local.yaml" -p unleash-local down --volumes --remove-orphans >/dev/null 2>&1; then
            if docker ps --filter "label=com.docker.compose.project=unleash-local" -q 2>/dev/null | grep -q .; then
                echo "[reset] ERREUR : échec de l'arrêt Compose unleash-local ; DATA_ROOT conservé." >&2
                return 1
            fi
        fi
    fi
    rm -rf "$DATA_ROOT"
    echo "[reset] DATA_ROOT ($DATA_ROOT) et stack unleash-local réinitialisés (ovtp_ops_pg_data jamais touché)."
}

case "$ACTION" in
    seed) cmd_seed ;;
    up) cmd_up ;;
    up-tui) cmd_up_tui ;;
    quickstart) cmd_quickstart ;;
    status) cmd_status ;;
    logs) cmd_logs ;;
    backup) cmd_backup ;;
    down) cmd_down ;;
    down-all) cmd_down_all ;;
    reset) cmd_reset ;;
    *)
        echo "Action inconnue : $ACTION" >&2
        exit 2
        ;;
esac
