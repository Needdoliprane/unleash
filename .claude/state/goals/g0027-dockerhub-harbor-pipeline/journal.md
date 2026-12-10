# Journal — `g0027-dockerhub-harbor-pipeline` (Mandat 16)

## 2026-12-09T21:30:00+01:00 — Phase 1 : Audit hygiène open-source & diagnostic Docker Hub `ovpt/unleash`

- Création du worktree isolé `.claude/worktrees/g0027-dockerhub-harbor-pipeline` sur `goal/g0027-dockerhub-harbor-pipeline` depuis `dev@4e319f8c` (`core.fileMode = false`).
- Audit arborescence locale (`find` + `git ls-files`) : seul `./.env` présent localement (exclu par `.dockerignore`) ; zéro `.state/`, `.pem`, `.key`, `.crt`, `.sqlite*` suivi dans `crates/` ou `apps/gui-renderer/`.
- Durcissement `.dockerignore` : exclusion explicite `.state/**`, `**/.state/**`, `**/.env*`, `**/*.pem`, `**/*.key`, `**/*.crt`, `**/*.p12`, `**/*.pfx`, `**/*.db*`, `deploy/*` (sauf `deploy/k8s/Dockerfile`), `HANDOFF.md`.
- Appel API Docker Hub authentifié (`needoliprane11` via `docker-credential-desktop`, zéro secret affiché) :
  - `GET https://hub.docker.com/v2/user/orgs/` → `HTTP 200`, `count=1`, `items=['dolicorp']`.
  - `GET https://hub.docker.com/v2/orgs/ovpt/` → `HTTP 404` ; `GET https://hub.docker.com/v2/users/ovpt/` → `HTTP 404`.
  - `GET https://hub.docker.com/v2/repositories/ovpt/unleash/` → `HTTP 404`.
  - `POST https://hub.docker.com/v2/repositories/` (`namespace="ovpt"`, `name="unleash"`, `is_private=false`) → **`HTTP 400`** (`failed to retrieve the organization userOrOrgName : ovpt`).
- Conséquence : Phase 1b (création `ovpt/unleash`) et Phase 2b (push `docker.io/ovpt/unleash` + rollout QA live) consignées **`BLOQUÉ`** jusqu'à la création manuelle par Louis de l'organisation `ovpt` (`https://hub.docker.com/orgs/new`) et du dépôt public `ovpt/unleash` (`https://hub.docker.com/orgs/ovpt/repositories`).

## 2026-12-09T21:38:00+01:00 — Phase 3 : Extension CI/CD `.github/workflows/container-image.yml` & `deploy/k8s/README.md`

- Extension de `.github/workflows/container-image.yml` :
  - Conserve 100 % la publication GHCR existante (`ghcr.io/needdoliprane/unleash`, `dev-<short-sha>` + `sha-<short-sha>`).
  - Ajoute la connexion conditionnelle Docker Hub lorsque `secrets.DOCKERHUB_USERNAME` et `secrets.DOCKERHUB_TOKEN` sont renseignés (étape `dockerhub` sans exposition des secrets, zéro casse sur PR/forks).
  - Ajoute le déclencheur `release: types: [published]` (tags `<version>`, sans `v` si semver, + `sha-<short-sha>`), refuse explicitement `:latest`, émet les labels OCI (`source`, `revision`, `version`, `created`, `licenses=Apache-2.0`) et publie les références `@sha256:…` dans `$GITHUB_STEP_SUMMARY`.
  - Validation YAML + 6 tests unitaires du script `meta` (dont 2 tests négatifs `:latest`) + 2 tests du script `ref` (`$GITHUB_STEP_SUMMARY`) : **PASS**.
- Mise à jour de `deploy/k8s/README.md` documentant la stratégie 2 registres (Harbor DEV + Docker Hub public `ovpt/unleash` QA + miroir GHCR), `imagePullSecrets: ovtp-registry-pull` en DEV, zéro pull secret en QA et les secrets GitHub requis.

## 2026-12-09T21:45:16+01:00 — Phase 2a : Build `linux/amd64` & Push Harbor DEV

- Premier essai `docker buildx build --platform linux/amd64` sous émulation QEMU `x86_64` : `rustc -vV` a subi `SIGSEGV` dans `realloc` sous QEMU user-mode sur Apple Silicon.
- Correction structurelle dans `deploy/k8s/Dockerfile` : passage de `gui-builder` et `rust-builder` à `FROM --platform=$BUILDPLATFORM` avec cross-compilation native (`gcc-x86-64-linux-gnu` + `rustup target add x86_64-unknown-linux-gnu` uniquement quand `BUILDARCH != TARGETARCH`, build natif inchangé sur GitHub Actions `ubuntu-latest`) + `ARG VCS_REF`/`IMAGE_VERSION`/`BUILD_DATE` pour les labels OCI.
- Build `linux/amd64` complet (3m 46s) et push vers Harbor DEV (`robot$dev+mac-push` via Trousseau `homelab-harbor-dev-push`) :
  - Référence immuable : **`registry.k8s.home.arpa/dev/unleash:sha-4e319f8c@sha256:83570a83c5500a9b2aadfb63a88a3ded80840622d0cb51610d7dbcb80672973a`**.
- Vérification de l'image pullée depuis Harbor DEV : `Arch=amd64`, `OS=linux`, `User=1000:1000`, labels OCI complets (`revision=4e319f8c…`, `licenses=Apache-2.0`), exécution `unleash 1.0.0` & `unleashd 1.0.0` OK, `index.html` + `favicon.svg` présents, zéro `.claude`/`.env`/`.state`/`.key`/`.pem` (`IMAGE_HYGIENE_AND_EXEC_OK`).

## 2026-12-09T21:46:25+01:00 — Phase 4 : Alignement `deploy/k8s/overlays/{dev,qa}` & qualification DEV + dry-run QA

- `deploy/k8s/overlays/dev/patches-dev.yaml` : ajout `imagePullSecrets: [{ name: ovtp-registry-pull }]` sur `Deployment/unleash` (car `Deployment/unleash` utilise `ServiceAccount/unleash`, sans toucher au `ServiceAccount/default` géré par `ovtp-ops`).
- `deploy/k8s/overlays/dev/kustomization.yaml` : pointe sur `registry.k8s.home.arpa/dev/unleash:sha-4e319f8c@sha256:83570a83c5500a9b2aadfb63a88a3ded80840622d0cb51610d7dbcb80672973a`.
- `deploy/k8s/overlays/qa/kustomization.yaml` : pointe sur `docker.io/ovpt/unleash:sha-4e319f8c@sha256:83570a83c5500a9b2aadfb63a88a3ded80840622d0cb51610d7dbcb80672973a` (public, zéro `imagePullSecret`).
- Validations K8s réelles :
  - `kubectl --context dev apply --dry-run=server -k deploy/k8s/overlays/dev` → **PASS** (9/9 ressources).
  - `kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa` → **PASS** (9/9 ressources, `qa-immutable-images` + PSS `restricted`).
  - Test négatif QA `:latest` → **REJETÉ** par `ValidatingAdmissionPolicy 'qa-immutable-images'` (`QA_IMMUTABLE_POLICY_REJECTED_LATEST_OK`).
  - Déploiement réel K8s DEV (`kubectl --context dev apply -k deploy/k8s/overlays/dev`) → rollout réussi en 8s, `pod/unleash-85974bfbb8-stzv4` `2/2 Running`, `imageID=registry.k8s.home.arpa/dev/unleash@sha256:83570a83c5500a9b2aadfb63a88a3ded80840622d0cb51610d7dbcb80672973a`.
  - Qualification E2E live `python3 -B tools/e2e/verify_k8s_unleash.py --env dev` → **10/10 PASS** (TLS strict, 301, en-têtes sécurité, SPA V1 UI 2026, OIDC PKCE S256, RBAC viewer 403, API/CSRF/SQLite XFS+NFS, SSE 84ms + `live_event=True`, logout + révocation, zéro fuite logs).
  - Pod K8s QA live (`pod/unleash-6f5dfcc97c-9w7c9`) volontairement préservé sans `apply` tant que `docker.io/ovpt/unleash` n'est pas créé par Louis.

## 2026-12-09T22:22:44+01:00 — Revue critique indépendante & durcissement `goal/g0027-review-fixes`

- Re-vérification live API Docker Hub (`needoliprane11`) : org `ovpt` toujours absente (`GET /v2/user/orgs/` = `['dolicorp']`, `GET /v2/orgs/ovpt/` = `404`, `GET /v2/repositories/ovpt/unleash/` = `404`) → blocage externe Phase 1b/2b confirmé.
- Correctifs appliqués dans `.claude/worktrees/g0027-review-fixes` (`3f39cfa3`) :
  - `.github/workflows/container-image.yml` : ajout `.claude/schemas/skill.schema.json` dans `on.push.paths`, validation stricte de la grammaire OCI (`^[A-Za-z0-9_][A-Za-z0-9._-]{0,127}$`, échec immédiat sur `.rc1`/`-rc1`/`!!!`/`   `/`rc/1`/>128 chars au lieu d'un strip silencieux ou d'un échec tardif après build), `::warning::` si un seul des deux secrets Docker Hub est configuré, garde `pull_request`, et vérification `^sha256:[0-9a-f]{64}$` sur `steps.build.outputs.digest` (**26 assertions PASS**).
  - `.dockerignore` : exclusion complémentaire de `.agents`, `.codex`, `.github`, `.ruff_cache`, `tools`, `.envrc`, `**/screenshots`, `**/.vitest*`, `**/coverage`, `**/*.sqlite3`, `**/*.der`, `**/*.csr`, `**/*.jks`, `**/kubeconfig*`, `**/*.secret*`, `**/*.log`.
  - `deploy/k8s/Dockerfile` : `${BUILDARCH:-}`/`${TARGETARCH:-}` sûrs sous `set -u` et permissions strictes `0755` répertoires / `0644` fichiers statiques sous `/usr/share/unleash-web/dist` (suppression du bit `+x` résiduel SMB sur `favicon.{ico,svg}`).
  - `deploy/k8s/README.md` : ajout de la promotion sans reconstruction `docker buildx imagetools create` Harbor DEV → `docker.io/ovpt/unleash` garantissant la parité exacte `@sha256:…`.
- Reconstruction `linux/amd64` post-`g0026` (`3f39cfa3`) et push Harbor DEV :
  - **`registry.k8s.home.arpa/dev/unleash:sha-3f39cfa3@sha256:19d3d78c4d9d37de7afda60098452a2d7a66e7852cf0ad1e99125ef5ab675eca`** (`Arch=amd64`, `OS=linux`, `User=1000:1000`, 0 fichier exécutable dans `dist/`, 0 fichier/chaîne sensible, `unleash 1.0.0`/`unleashd 1.0.0` OK).
- Déploiement live K8s DEV (`pod/unleash-7dd9f6687d-zvl6w` `2/2 Running`), logs structurés `unleashd` UTC ISO-8601 (`F-FUNC-04b`, `daemon_epoch=3->4` confirmant la persistance NFS) vérifiés, `verify_k8s_unleash.py --env dev` **10/10 PASS** (SSE 147ms + `live_event=True`).
- `deploy/k8s/overlays/{dev,qa}/kustomization.yaml` alignés sur `sha-3f39cfa3@sha256:19d3d78c…`, `kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa` **9/9 PASS** + rejet négatif `:latest` confirmé, pod QA live `unleash-6f5dfcc97c-9w7c9` préservé intact.
- Vérifications CI & outils : GitHub Actions `container-image` run `48404452754` sur `dev@1b27462f` **SUCCESS** (native `ubuntu-latest` + skip propre Docker Hub) ; `python3 -B -m unittest discover -s tools -v` **37 tests OK (skipped=1)**.

## 2026-12-10T21:46:53+01:00 — Clôture par substitution (`g0030-dolicorp-dockerhub-qa`)

- Le blocage `ovpt/unleash` est levé par bascule vers le dépôt public `docker.io/dolicorp/unleash` (`is_private: false`) dans `g0030-dolicorp-dockerhub-qa` (CI `48642483501`, Docker Scout A 94 %, rollout K8s DEV & QA `sha-134ab94d@sha256:58c25ea12aafb19d5c8879c8fd9d508b692f2a39c6f40f2f7f498aa51c80069c`, `verify_k8s_unleash.py` DEV 10/10 & QA `--compare-dev` 11/11 PASS).
