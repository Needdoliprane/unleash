#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Déploiements spécialisés : up-web-docker, up-oidc, up-mysql, up-nats, up-guard, k8s-dry-run, up-k8s-dev.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$SCRIPT_DIR/common.sh"

MODE="${1:-}"

cmd_up_web_docker() {
    if ! command -v docker >/dev/null 2>&1 || ! run_with_timeout 6 docker compose version >/dev/null 2>&1; then
        echo "[up-web-docker] Erreur : docker + docker compose requis (ou Docker Desktop indisponible)." >&2
        exit 1
    fi
    if port_is_listening "$DOCKER_WEB_PORT"; then
        if web_status_ok "$DOCKER_WEB_PORT" && [ "${REBUILD:-0}" != "1" ]; then
            echo "[up-web-docker] Déjà actif sur http://127.0.0.1:$DOCKER_WEB_PORT"
            return 0
        fi
        if [ "${REBUILD:-0}" != "1" ]; then
            echo "[up-web-docker] Erreur : port 127.0.0.1:$DOCKER_WEB_PORT occupé. Essayez DOCKER_WEB_PORT=17443." >&2
            exit 1
        fi
    fi

    compose_file="$REPO_ROOT/deploy/web/compose.local.yaml"
    export DOCKER_WEB_PORT
    if [ "${REBUILD:-0}" = "1" ] || ! run_with_timeout 8 docker image inspect "${UNLEASH_DOCKER_IMAGE:-ovpt/unleash-runtime:local}" >/dev/null 2>&1; then
        echo "[up-web-docker] Construction de l'image runtime Unleash..."
        DOCKER_WEB_PORT="$DOCKER_WEB_PORT" docker compose -f "$compose_file" -p unleash-local up -d --build --wait
    else
        echo "[up-web-docker] Démarrage avec l'image ${UNLEASH_DOCKER_IMAGE:-ovpt/unleash-runtime:local}..."
        DOCKER_WEB_PORT="$DOCKER_WEB_PORT" docker compose -f "$compose_file" -p unleash-local up -d --no-build --wait
    fi
    if wait_for_web_ok "$DOCKER_WEB_PORT" 40; then
        echo "[up-web-docker] Prêt → http://127.0.0.1:$DOCKER_WEB_PORT (données persistées dans volume unleash_local_data)"
    else
        echo "[up-web-docker] ERREUR : http://127.0.0.1:$DOCKER_WEB_PORT ne répond pas 200." >&2
        docker compose -f "$compose_file" -p unleash-local logs --tail=30 >&2 || true
        exit 1
    fi
}

cmd_up_oidc() {
    if ! command -v docker >/dev/null 2>&1 || ! run_with_timeout 8 docker network inspect ovtp-identity >/dev/null 2>&1; then
        echo "[up-oidc] Réseau Docker 'ovtp-identity' introuvable (ou Docker CLI indisponible)." >&2
        echo "  Démarrez d'abord Keycloak dans OVTP_OPS_DIR ($OVTP_OPS_DIR) ou consultez docs/web-and-oidc.md." >&2
        exit 1
    fi
    if port_is_listening 17432 && [ "${REBUILD:-0}" != "1" ] && [ "${RESET:-0}" != "1" ]; then
        if curl -fsSk --resolve "unleash.ovpt.localhost:17432:127.0.0.1" \
            "https://unleash.ovpt.localhost:17432/api/v1/auth/status" 2>/dev/null | grep -q '"auth_mode":"oidc"'; then
            echo "[up-oidc] Stack OIDC déjà active et saine sur https://unleash.ovpt.localhost:17432 (REBUILD=1 pour restager)."
            return 0
        fi
    fi
    if [ -f "$REPO_ROOT/tools/e2e/stage_ovtp_ops_stack.py" ]; then
        echo "[up-oidc] Staging des certificats et volumes via deploy/web/compose.ovtp-ops.yaml..."
        skip_flag=""
        if [ "${REBUILD:-0}" != "1" ] && run_with_timeout 6 docker image inspect ovpt/unleash-runtime:local >/dev/null 2>&1; then
            skip_flag="--skip-image-build"
        fi
        # shellcheck disable=SC2086
        python3 -B "$REPO_ROOT/tools/e2e/stage_ovtp_ops_stack.py" --repo-root "$REPO_ROOT" --ovtp-ops "$OVTP_OPS_DIR" $skip_flag
    fi
    echo "[up-oidc] Démarrage des conteneurs deploy/web/compose.ovtp-ops.yaml..."
    docker compose -f "$REPO_ROOT/deploy/web/compose.ovtp-ops.yaml" up -d --wait
    echo "[up-oidc] Stack OIDC prête :"
    echo "  URL navigateur : https://unleash.ovpt.localhost:17432"
    if [ -f "$REPO_ROOT/QUICK_TEST.local.md" ]; then
        echo "  Comptes locaux : consultez QUICK_TEST.local.md (hors Git, chmod 0600)"
    fi
}

cmd_up_mysql() {
    cat <<'EOF'
=== Frontière V1 Persistence MySQL (ADR-21) ===
En V1, SQLite est le moteur runtime actif unique d'unleashd.
`StorageBackend::MySql` échoue volontairement à la barrière de démarrage (`StorageBackendUnavailable`, fail-closed)
et les 23 tests `t_f002_mysql_*` nécessitent un serveur MySQL 8.4 TLS + feature `mysql`.
Exécution de la vérification réelle de barrière ADR-21 (`t_f001_006_startup_barrier`)...
EOF
    cargo test --manifest-path "$REPO_ROOT/Cargo.toml" --locked -p unleash-daemon --test t_f001_006_startup_barrier
}

cmd_up_nats() {
    cat <<'EOF'
=== Passerelle temps réel SSE & Contrat ADR-26 (AIFM C12 / NATS JetStream) ===
Invariant INV-032 / ADR-24 / ADR-26 : Unleash reste 100 % sans dépendance NATS ni PostgreSQL.
NATS JetStream vit au-dessus dans AIFM C12 ; Unleash expose SSE (/api/v1/events) et `worker-missions.v2`.
EOF
    "$REPO_ROOT/tools/make/daemon.sh" up
    echo "[up-nats] 1/2 Vérification du flux SSE temps réel /api/v1/events..."
    python3 - "$WEB_PORT" <<'PY'
import http.cookiejar, json, sys, urllib.request
base = f"http://127.0.0.1:{int(sys.argv[1])}"
jar = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
with opener.open(f"{base}/api/v1/auth/status", timeout=3) as st:
    assert st.status == 200, f"auth/status HTTP {st.status}"
    csrf = json.loads(st.read().decode("utf-8"))["csrf_token"]
req = urllib.request.Request(
    f"{base}/api/v1/events",
    headers={"Accept": "text/event-stream", "X-Unleash-CSRF": csrf},
)
with opener.open(req, timeout=3) as resp:
    ctype = resp.headers.get("Content-Type", "")
    assert resp.status == 200 and "text/event-stream" in ctype, f"SSE invalide: {resp.status} {ctype}"
    print(f"  [OK] GET /api/v1/events -> HTTP {resp.status} ({ctype})")
PY
    echo "[up-nats] 2/2 Qualification du contrat ADR-26 worker-missions.v2 (worker_missions_v2_batch)..."
    cargo test --manifest-path "$REPO_ROOT/Cargo.toml" --locked -p unleash-aifm-bootstrap --test worker_missions_v2_batch
    if [ -n "${AIFM_URL:-}" ]; then
        echo "[up-nats] Sonde optionnelle AIFM C12 ($AIFM_URL)..."
        if curl -fsS --max-time 3 "$AIFM_URL/healthz" >/dev/null 2>&1 || curl -fsS --max-time 3 "$AIFM_URL/health" >/dev/null 2>&1; then
            echo "  [OK] AIFM C12 joignable sur $AIFM_URL"
        else
            echo "  [WARN] AIFM C12 injoignable sur $AIFM_URL (non bloquant pour Unleash autonome)."
        fi
    fi
}

cmd_up_guard() {
    echo "=== AI-Guard / GuardPort v1.1 (unleash.guard_mapping.approval_v1) ==="
    if [ -n "${AI_GUARD_URL:-}" ]; then
        echo "[up-guard] Sonde AI_GUARD_URL configuré ($AI_GUARD_URL)..."
        ca_opt=""
        if [ -n "${AI_GUARD_CA_CERT:-}" ]; then
            ca_opt="--cacert $AI_GUARD_CA_CERT"
        fi
        # shellcheck disable=SC2086
        if ! curl -fsS --max-time 4 $ca_opt "$AI_GUARD_URL/v1/health" >/dev/null 2>&1 && ! curl -fsS --max-time 4 $ca_opt "$AI_GUARD_URL/healthz" >/dev/null 2>&1; then
            echo "[up-guard] Erreur : AI_GUARD_URL ($AI_GUARD_URL) ne répond ni sur /v1/health ni sur /healthz." >&2
            exit 1
        fi
        echo "[up-guard] AI-Guard externe sain. Lancement de la démonstration GuardPort v1.1..."
    else
        echo "[up-guard] Lancement du scénario complet GuardPort v1.1 (serveur HTTPS TLS + allow/deny/approval_v1)..."
    fi
    "$REPO_ROOT/examples/08-unleash-with-ai-guard/run.sh"
}

cmd_k8s_dry_run() {
    if ! command -v kubectl >/dev/null 2>&1; then
        echo "[k8s-dry-run] Erreur : kubectl introuvable." >&2
        exit 1
    fi
    echo "[k8s-dry-run] Rendu Kustomize DEV & QA..."
    kubectl kustomize "$REPO_ROOT/deploy/k8s/overlays/dev" >/dev/null
    kubectl kustomize "$REPO_ROOT/deploy/k8s/overlays/qa" >/dev/null
    echo "  [OK] Overlays dev et qa rendus sans erreur."
    if [ -f "$HOME/homelab-k8s/env.sh" ]; then
        # shellcheck disable=SC1091
        . "$HOME/homelab-k8s/env.sh"
    fi
    if [ -n "${KUBECONFIG:-}" ] && [ -f "${KUBECONFIG}" ]; then
        echo "[k8s-dry-run] Validation serveur (--dry-run=server) DEV..."
        kubectl --context "${KUBE_DEV_CONTEXT:-dev}" apply --dry-run=server -k "$REPO_ROOT/deploy/k8s/overlays/dev"
        echo "[k8s-dry-run] Validation serveur (--dry-run=server) QA..."
        kubectl --context "${KUBE_QA_CONTEXT:-qa}" apply --dry-run=server -k "$REPO_ROOT/deploy/k8s/overlays/qa"
    else
        echo "  [INFO] KUBECONFIG non défini : rendu kustomize local validé (--dry-run=server ignoré)."
    fi
}

cmd_up_k8s_dev() {
    if ! command -v kubectl >/dev/null 2>&1; then
        echo "[up-k8s-dev] Erreur : kubectl introuvable." >&2
        exit 1
    fi
    if [ -f "$HOME/homelab-k8s/env.sh" ]; then
        # shellcheck disable=SC1091
        . "$HOME/homelab-k8s/env.sh"
    fi
    if [ -z "${KUBECONFIG:-}" ]; then
        echo "[up-k8s-dev] Erreur : configurez KUBECONFIG (ou ~/homelab-k8s/env.sh) pour déployer sur K8s DEV." >&2
        exit 1
    fi
    kubectl --context "${KUBE_DEV_CONTEXT:-dev}" apply --dry-run=server -k "$REPO_ROOT/deploy/k8s/overlays/dev"
    kubectl --context "${KUBE_DEV_CONTEXT:-dev}" apply -k "$REPO_ROOT/deploy/k8s/overlays/dev"
    kubectl --context "${KUBE_DEV_CONTEXT:-dev}" -n unleash rollout status deploy/unleash --timeout=120s
}

case "$MODE" in
    up-web-docker) cmd_up_web_docker ;;
    up-oidc) cmd_up_oidc ;;
    up-mysql) cmd_up_mysql ;;
    up-nats) cmd_up_nats ;;
    up-guard) cmd_up_guard ;;
    k8s-dry-run) cmd_k8s_dry_run ;;
    up-k8s-dev) cmd_up_k8s_dev ;;
    *)
        echo "Mode inconnu : $MODE" >&2
        exit 2
        ;;
esac
