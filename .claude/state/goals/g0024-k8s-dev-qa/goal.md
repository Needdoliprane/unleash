# g0024-k8s-dev-qa — Déploiement OVPT Unleash sur Kubernetes DEV & QA (`homelab-k8s` + Keycloak mutualisé `ovtp-ops`)

- Statut : in_progress
- Demandé : 2026-12-09T15:14:32+01:00 par l'utilisateur (« go pour lé deploiement dev et qualif ») ; outil : Antigravity
- Branche : `goal/g0024-k8s-dev-qa` ; base : `dev@f21b14dd`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Packaging conteneur immuable `linux/amd64`** : `deploy/k8s/Dockerfile` (multi-stage non-root `1000:1000`, zéro secret, binaires release `unleash`, `unleashd`, `unleash-process-host`, `unleash-agent-worker` + bundle `apps/gui-renderer/dist`), `.dockerignore` strict (excluant `.env`, `.git`, `.claude/worktrees`, `target`) et workflow GitHub Actions `.github/workflows/container-image.yml` publiant sur `ghcr.io/needdoliprane/unleash` avec digest `@sha256:…`.
2. **Manifestes déclaratifs Kustomize (`deploy/k8s/`)** : `base/` + `overlays/dev/` + `overlays/qa/` strictement cantonnés au namespace `unleash` (respect du RACI `ovtp-ops-platform`), conformes PodSecurity `restricted`, `homelab.k8s/immutable-images: required`, `INV-032` (`unleashd` UDS `0600` uniquement, aucun port TCP ; `unleash-web` sans accès au volume SQLite ; `unleashd` sans accès au secret OIDC), `INV-052`, `Certificate` `homelab-ca`, `IngressRoute` Traefik + `ServersTransport` SSE non bufferisé + en-têtes sécurité.
3. **Déploiement & qualification E2E en DEV (`kubectl --context dev -n unleash`)** : déploiement sur `https://unleash.dev.k8s.home.arpa` raccordé au realm `unleash` (`https://sso.dev.k8s.home.arpa/realms/unleash`), stockage `truenas-nfs-dev`, validation E2E complète via `tools/e2e/verify_k8s_unleash.py --env dev` (TLS strict, redirection 301, en-têtes sécurité, OIDC PKCE S256 réel `unleash-operator`, refus fail-closed `unleash-viewer`, persistance SQLite `unleashd` sur NFS, SSE `/api/v1/events`, déconnexion, zéro fuite de secret).
4. **Promotion DEV → QA (`kubectl --context qa -n unleash`)** : promotion du **même digest `@sha256:…`** qualifié en DEV vers `https://unleash.qa.k8s.home.arpa` avec la configuration et les secrets propres à QA (`https://sso.qa.k8s.home.arpa/realms/unleash`, `truenas-nfs-qa` `Retain`), contrôle `--dry-run=server` contre `qa-immutable-images`, puis validation E2E complète `verify_k8s_unleash.py --env qa` et preuve d'isolation DEV ≠ QA + non-régression `ovtp-ops` Docker local & K8s.

## Rattachement

Jalon : Post-M7 Exploitation K8s DEV & QA (`ADR-27`, `homelab-k8s`, `ovtp-ops-platform`) — Features : F001, F014, F015, F017 — Invariants : INV-003, INV-032, INV-046, INV-052.

## Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Statut |
| --- | --- | --- |
| Phase 1 — Dockerfile, `.dockerignore`, workflow GHCR, Kustomize `deploy/k8s/`, `verify_k8s_unleash.py` | Fichiers validés (`kustomize build`, `py_compile`, Gate 1 audit statique PASS) | DONE |
| Phase 2 — Publication image immuable `linux/amd64` (`ghcr.io/needdoliprane/unleash@sha256:…`) | Digest vérifié et pullable par Talos DEV/QA | EN COURS |
| Phase 3 — Déploiement & E2E K8s DEV (`unleash.dev.k8s.home.arpa`) | Pod Ready + Certificate Ready + `verify_k8s_unleash.py --env dev` PASS | TODO |
| Phase 4 — Promotion & E2E K8s QA (`unleash.qa.k8s.home.arpa`) | Même `imageID` digest que DEV + `verify_k8s_unleash.py --env qa` PASS | TODO |
| Phase 5 — `.claude/`, `HANDOFF.md`, merge `dev`, push `origin/dev` & CI 5/5 | CI verte + worktree retiré | TODO |

## Résultat

En cours d'exécution ; voir [`HANDOFF.md`](../../../HANDOFF.md) et le [journal](journal.md).
