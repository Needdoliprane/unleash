# g0024-k8s-dev-qa — Déploiement OVPT Unleash sur Kubernetes DEV & QA (`homelab-k8s` + Keycloak mutualisé `ovtp-ops`)

- Statut : done
- Demandé : 2026-12-09T15:14:32+01:00 par l'utilisateur (« go pour lé deploiement dev et qualif ») ; outil : Antigravity
- Clôturé : 2026-12-09T16:45:00+01:00
- Branche : `goal/g0024-k8s-dev-qa` ; base : `dev@f21b14dd` ; intégré sur `dev` (worktree & branche retirés)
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
| Phase 2 — Publication image immuable `linux/amd64` (`ghcr.io/needdoliprane/unleash@sha256:…`) | Digest vérifié (`sha256:5dcc4168…`) et pullable anonymement (`200`) | DONE |
| Phase 3 — Déploiement & E2E K8s DEV (`unleash.dev.k8s.home.arpa`) | Pod 2/2 Ready + Certificate Ready + `verify_k8s_unleash.py --env dev` 10/10 PASS + persistance NFS vérifiée sur `rollout restart` | DONE |
| Phase 4 — Promotion & E2E K8s QA (`unleash.qa.k8s.home.arpa`) | Même `imageID` digest que DEV (`sha256:5dcc4168…`) + `verify_k8s_unleash.py --env qa --compare-dev` 11/11 PASS | DONE |
| Phase 5 — `.claude/`, `HANDOFF.md`, merge `dev`, push `origin/dev` & CI 5/5 | Gate 2 PASS + `.claude/` `0 errors` + CI verte + worktree retiré | DONE |

## Résultat

Objectif atteint et vérifié indépendamment (Gate 1 PASS + Gate 2 PASS) :
- **Image immuable `linux/amd64` publiée sur GHCR** (`run 48333831566`, `dev@307c3350`, visibilité `public`, pull anonyme `HTTP 200`) : `ghcr.io/needdoliprane/unleash:dev-307c3350@sha256:5dcc4168532e13d73ca4a173e526707c35a3a3cb4ad45349450dd1785d7032af`.
- **K8s DEV (`kubectl --context dev -n unleash`)** : `https://unleash.dev.k8s.home.arpa` (`192.168.1.215`), `deploy/unleash` 2/2 Ready (`pod/unleash-778d8b77f9-g658g`), `Certificate/unleash-web-tls` Ready (`homelab-ca`), `PVC/unleash-data` Bound (`truenas-nfs-dev`), `REQ-CORE-001` (SQLite WAL sur `emptyDir` local XFS `/var/lib/unleash` + hydratation/synchronisation atomique `SIGTERM` vers TrueNAS NFS `/var/lib/unleash-persist`, vérifiée par `rollout restart`), `INV-032`/`INV-046`/`INV-052`, `verify_k8s_unleash.py --env dev` **10/10 PASS**.
- **K8s QA (`kubectl --context qa -n unleash`)** : `https://unleash.qa.k8s.home.arpa` (`192.168.1.230`), promotion du **même digest** (`sha256:5dcc4168532e13d73ca4a173e526707c35a3a3cb4ad45349450dd1785d7032af`), `--dry-run=server` validé (`qa-immutable-images` + PSS `restricted`), `deploy/unleash` 2/2 Ready (`pod/unleash-6f5dfcc97c-9w7c9`), `Certificate/unleash-web-tls` Ready (`homelab-ca`), `PVC/unleash-data` Bound (`truenas-nfs-qa`, `Retain`), `verify_k8s_unleash.py --env qa --compare-dev` **11/11 PASS** (parité `imageID` exacte, isolation CA/TLS/secrets/sessions DEV ≠ QA).
- **Non-régression `ovtp-ops`** : `verify-k8s-keycloak.py --env dev` & `--env qa --compare-dev` **ALL PASS** ; Docker local `ovtp-ops/scripts/verify.py` **8/8 HTTPS PASS** (2 checks `docker run` CLI bloqués par un hang du socket Docker Desktop de l'hôte, non lié à Unleash) ; zéro écriture dans `/Volumes/personal_folder/ovtp-ops`.

Voir [`HANDOFF.md`](../../../../HANDOFF.md) et le [journal](journal.md).
