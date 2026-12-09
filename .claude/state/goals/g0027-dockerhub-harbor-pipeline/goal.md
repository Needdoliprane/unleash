# g0027-dockerhub-harbor-pipeline — Dépôt Docker Hub public (`ovpt/unleash`), pipeline `linux/amd64` Harbor DEV → Docker Hub QA & CI/CD

- Statut : blocked
- Demandé : 2026-12-09T21:26:53+01:00 par l'utilisateur (Mandat 16 — `/goal /boost`) ; outil : Antigravity
- Branche : `goal/g0027-dockerhub-harbor-pipeline` ; base : `dev@4e319f8c`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Phase 1 — Audit hygiène open-source & dépôt Docker Hub public `ovpt/unleash`** :
   - Auditer et durcir `.dockerignore` et `deploy/k8s/Dockerfile` (zéro `.env`, `.state/`, secret, clé ou configuration homelab privée dans le contexte de build ou l'image runtime ; labels OCI `source`, `revision`, `version`, `created`, `licenses=Apache-2.0`).
   - Créer et vérifier le dépôt public `docker.io/ovpt/unleash` (`is_private: false`) via l'API Docker Hub (`needoliprane11`). En cas d'absence de l'organisation `ovpt` ou de droits insuffisants, consigner `BLOQUÉ` dans `HANDOFF.md` avec les liens directs pour Louis.
2. **Phase 2 — Build `linux/amd64` + Push Harbor DEV & Docker Hub QA** :
   - Construire `deploy/k8s/Dockerfile` en `--platform linux/amd64` avec un tag immuable traçable (`sha-4e319f8c`, jamais `:latest`).
   - Pousser vers Harbor DEV (`registry.k8s.home.arpa/dev/unleash:sha-4e319f8c`) via le robot `robot$dev+mac-push` (`homelab-harbor-dev-push`) et relever le digest exact `@sha256:…`.
   - Pousser vers `docker.io/ovpt/unleash:sha-4e319f8c` (dès déblocage org `ovpt`) et vérifier l'accès anonyme + architecture `linux/amd64`.
3. **Phase 3 — Extension CI/CD `.github/workflows/container-image.yml` & documentation `deploy/k8s/README.md`** :
   - Étendre `.github/workflows/container-image.yml` sans casser la publication GHCR existante pour publier aussi sur `docker.io/ovpt/unleash` lorsque `secrets.DOCKERHUB_USERNAME` et `secrets.DOCKERHUB_TOKEN` sont configurés, avec tags immuables identiques (`sha-<short-sha>`, `<version>` sur GitHub Release, refus `:latest`), labels OCI et résumé `@sha256:…` dans `$GITHUB_STEP_SUMMARY`.
   - Documenter dans `deploy/k8s/README.md` la stratégie 2 registres (Harbor DEV + Docker Hub public `ovpt/unleash` QA) et les secrets GitHub requis.
4. **Phase 4 — Alignement des manifestes `deploy/k8s/overlays/{dev,qa}` & vérifications K8s réelles** :
   - Aligner `deploy/k8s/overlays/dev/` sur `registry.k8s.home.arpa/dev/unleash:sha-4e319f8c@sha256:83570a83…` (avec `imagePullSecrets: [{ name: ovtp-registry-pull }]`), déployer en DEV et qualifier de bout en bout (`verify_k8s_unleash.py --env dev`).
   - Aligner `deploy/k8s/overlays/qa/` sur `docker.io/ovpt/unleash:sha-4e319f8c@sha256:83570a83…` (public, zéro `imagePullSecret`) et valider via `kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa` (`qa-immutable-images` + PSS `restricted`).

## Rattachement

Jalon : Post-M7 Pipeline Registres & Exploitation K8s DEV/QA (`ADR-27`, `homelab-k8s`, `ovtp-ops-platform`) — Features : F001, F014, F015, F017 — Invariants : INV-032, INV-046, INV-052.

## Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Statut |
| --- | --- | --- |
| Phase 1a — Audit & durcissement `.dockerignore` / `deploy/k8s/Dockerfile` | Zéro `.env`/`.state/`/`.claude/`/clé dans le contexte et l'image runtime ; cross-compile `$BUILDPLATFORM`, assets statiques `0644`, labels OCI | DONE |
| Phase 1b — Création dépôt public `docker.io/ovpt/unleash` (`is_private: false`) | **Action Louis** : créer l'organisation `ovpt` (`https://hub.docker.com/orgs/new`) puis le dépôt public `ovpt/unleash` (`https://hub.docker.com/orgs/ovpt/repositories`) — `POST /v2/repositories/` a renvoyé `HTTP 400 failed to retrieve the organization userOrOrgName : ovpt` (`GET /v2/user/orgs/` = `['dolicorp']`, re-vérifié en revue indépendante) | BLOQUÉ |
| Phase 2a — Build `linux/amd64` & push Harbor DEV | `registry.k8s.home.arpa/dev/unleash:sha-3f39cfa3@sha256:19d3d78c4d9d37de7afda60098452a2d7a66e7852cf0ad1e99125ef5ab675eca` (post-`g0026`) vérifié `linux/amd64`, `uid=1000`, assets `0644` (zéro exécutable dans `dist/`), `unleash 1.0.0`/`unleashd 1.0.0`, zéro fuite | DONE |
| Phase 2b — Push Docker Hub public `docker.io/ovpt/unleash` & pull anonyme | Promouvoir le digest exact `sha256:19d3d78c…` via `docker buildx imagetools create -t docker.io/ovpt/unleash:sha-3f39cfa3 registry.k8s.home.arpa/dev/unleash:sha-3f39cfa3@sha256:19d3d78c…`, vérifier `is_private: false` + manifest anonyme `linux/amd64`, puis appliquer QA (`kubectl --context qa apply -k deploy/k8s/overlays/qa` + `verify_k8s_unleash.py --env qa --compare-dev`) | BLOQUÉ |
| Phase 3 — Extension `.github/workflows/container-image.yml` + `deploy/k8s/README.md` | Double publication GHCR + Docker Hub conditionnelle (warning secrets partiels, garde `pull_request`, validation stricte grammaire OCI tags & `sha256:` digest, `.claude/schemas/skill.schema.json` dans `push.paths`), labels OCI, `$GITHUB_STEP_SUMMARY`, doc 2 registres (26 assertions bash/YAML PASS + run CI `48404452754` SUCCESS) | DONE |
| Phase 4 — Alignement `deploy/k8s/overlays/{dev,qa}` & qualification DEV + dry-run QA | DEV déployé depuis Harbor post-`g0026` (`pod/unleash-7dd9f6687d-zvl6w`, logs `unleashd` UTC ISO-8601 `F-FUNC-04b` vérifiés zéro-secret, `verify_k8s_unleash.py --env dev` **10/10 PASS**) ; QA `--dry-run=server` **PASS** (et rejet `:latest` confirmé par `qa-immutable-images`) ; pod QA live préservé sain | DONE (rollout live QA en attente Phase 2b) |
