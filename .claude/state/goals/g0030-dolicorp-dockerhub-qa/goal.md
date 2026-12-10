# g0030-dolicorp-dockerhub-qa — CI/CD & Push vers Docker Hub public `docker.io/dolicorp/unleash` (SBOM/SLSA, Docker Scout & Bascule K8s DEV/QA)

- Statut : done
- Demandé : 2026-12-10T20:19:12Z par l'utilisateur (Mandat 25) ; outil : Antigravity
- Branche : `goal/g0030-dolicorp-dockerhub-qa` ; base : `dev@9dc8d922`
- Worktree isolé : `.claude/worktrees/g0030-dolicorp-dockerhub-qa`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Phase 1 — CI/CD (`docker.io/dolicorp/unleash`, OAT `dckr_oat_*` -> `dolicorp`, `ubuntu-24.04`, `branches: [main, dev]`, Docker Scout pré-push + post-push + `$GITHUB_STEP_SUMMARY`), `deploy/k8s/README.md`, `deploy/k8s/overlays/qa/kustomization.yaml` & `tools/test_container_hardening.py`** :
   - Migrer toute référence `docker.io/ovpt/unleash` / `ovpt/unleash` vers `docker.io/dolicorp/unleash` (`dolicorp/unleash` public, zéro `imagePullSecret` en QA).
   - Ajouter la validation OAT (`dckr_oat_*` => `DOCKERHUB_USERNAME == dolicorp`, fail-fast `exit 1` sans fuite de secret), épingler `runs-on: ubuntu-24.04`, étendre `on.push.branches` à `[main, dev]`, conserver `provenance: mode=max` + `sbom: true` + gate pré-push Docker Scout (repli Trivy), ajouter la vérification post-push Docker Scout sur `DOCKERHUB_REF`, puis écrire `$GITHUB_STEP_SUMMARY`.
   - Étendre `tools/test_container_hardening.py`, vérifier `.dockerignore` et `deploy/k8s/Dockerfile`, valider tests bash/YAML + `unittest discover -s tools` + `generate_sbom.py --check-spdx`, intégrer sur `dev` et pousser `origin/dev`.
2. **Phase 2 — Vérification du push réel `docker.io/dolicorp/unleash` (CI `ubuntu-24.04`), lecture anonyme, Docker Scout & miroir digest identique sur Harbor DEV** :
   - Suivre `container-image.yml` jusqu'au vert (`GHCR_REF` + `DOCKERHUB_REF` + SBOM/SLSA `mode=max` + Docker Scout pré-push & post-push PASS).
   - Vérifier en lecture anonyme (`DOCKER_CONFIG` vide éphémère) via `docker buildx imagetools inspect` et `docker scout quickview`/`cves`.
   - Miroiter l'index OCI `@sha256:<digest>` exact sans reconstruction vers `registry.k8s.home.arpa/dev/unleash:sha-<short>`, confirmer l'identité bit-à-bit et `docker scout cves` (`exit 0`).
3. **Phase 3 — Alignement K8s DEV & QA + Déploiement réel + Qualification E2E (`dev` & `qa --compare-dev`) + Clôture** :
   - Aligner `deploy/k8s/overlays/{dev,qa}/kustomization.yaml` sur `sha-<short>@sha256:<digest>`.
   - Valider et appliquer DEV & QA (`--dry-run=server`, rollout `2/2 Running`, parité `imageID`, zéro `imagePullSecret` en QA).
   - Exécuter `verify_k8s_unleash.py --env dev` (10/10 PASS) et `verify_k8s_unleash.py --env qa --compare-dev` (11/11 PASS).
   - Clôturer `goal.md` (`done`), lever `[BLOQUÉ]` dans `HANDOFF.md`, valider dossier `.claude/` (`0 errors`), SBOM & `tools`, intégrer `--no-ff` sur `dev`, nettoyer worktree/branche et pousser `origin/dev`.

## Rattachement

Jalon : Post-M7 Pipeline Registres & Exploitation K8s DEV/QA (`ADR-27`, Mandat 25) — Features : F001, F014, F015, F017 — Invariants : INV-032, INV-046, INV-052.

## Critères de terminé

- [x] Phase 1 : `.github/workflows/container-image.yml`, `deploy/k8s/README.md`, `deploy/k8s/overlays/qa/kustomization.yaml` et `tools/test_container_hardening.py` validés (tests bash OAT/YAML + `unittest discover -s tools` + `generate_sbom.py --check-spdx`), fusionnés sur `dev` et poussés sur `origin/dev`.
- [x] Phase 2 : Run CI `container-image.yml` vert (`ubuntu-24.04`), lecture anonyme `docker.io/dolicorp/unleash:sha-<short>@sha256:<digest>` (index OCI + attestations SBOM/SLSA), Docker Scout `0C / 0H fixable`, et miroir digest identique sur `registry.k8s.home.arpa/dev/unleash:sha-<short>@sha256:<digest>`.
- [x] Phase 3 : Overlays K8s DEV & QA alignés, rollouts `2/2 Running` sur même `imageID`, `verify_k8s_unleash.py --env dev` 10/10 PASS, `verify_k8s_unleash.py --env qa --compare-dev` 11/11 PASS, dossier `.claude/` `0 errors`, `HANDOFF.md` à jour, merge `dev` + push `origin/dev` + worktree retiré.

## Hors périmètre

- Dépôts et namespaces hors `Unleash` et `namespace: unleash` (`ovpt-aifm`, `ovpt-hector`, `ai-guard`, `ovtp-ops`, `ovtp-identity`, `~/homelab-k8s`).
- `main`, force-push, tag `:latest`, `unleash-qualif-v1-nativegui`, exposition de secret (`INV-052`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Phase 1 | CI/CD `dolicorp/unleash`, doc, tests & intégration `dev` | `.github/workflows/container-image.yml`, `deploy/k8s/README.md`, `deploy/k8s/overlays/qa/kustomization.yaml`, `tools/test_container_hardening.py`, `HANDOFF.md`, `.claude/state/goals/g0030-dolicorp-dockerhub-qa/**` | — | `implementer` | `standard` | Tests bash OAT/YAML, `unittest discover -s tools`, `--check-spdx`, push `origin/dev` | done |
| Phase 2 | Suivi CI réelle, vérif anonyme `dolicorp/unleash`, Scout & miroir Harbor DEV | `HANDOFF.md`, `.claude/state/goals/g0030-dolicorp-dockerhub-qa/**` | Phase 1 | `verifier` | `standard` | `gh run watch`, `imagetools inspect`, `docker scout cves`, miroir Harbor DEV | done |
| Phase 3 | Overlays K8s DEV/QA, rollouts, `verify_k8s_unleash.py` DEV+QA & clôture | `deploy/k8s/overlays/{dev,qa}/kustomization.yaml`, `HANDOFF.md`, `.claude/state/**` | Phase 2 | `integrator` | `standard` | `verify_k8s_unleash.py` 10/10 & 11/11, `validate.py` `0 errors`, merge `dev` | done |

### Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Clôture `g0030` | Toutes les phases terminées et vérifiées (`done`) | — |

## Résultat

- **CI/CD & Registres** : `.github/workflows/container-image.yml` (`ubuntu-24.04`, `branches: [main, dev]`, validation OAT `dckr_oat_* -> dolicorp`, pull anonyme `library/*` avant login Docker Hub, `provenance: mode=max`, `sbom: true`, gates Docker Scout pré-push et post-push sur `DOCKERHUB_REF`, tag `main-<short-sha>` sur `main`, `primary_tag` sans fuite de secret en job output) a réussi en live sur `dev@134ab94d` (run `48642483501`) puis sur `dev@7db1ab01` (run `48649072524`, `3m02s`, 0 warning `Skip output`) : `docker.io/dolicorp/unleash:sha-7db1ab01@sha256:e00b9aad367d0ef3197d2772a6be86c9632e1bc458ebf79c13ff5f065ee38bc8` et `ghcr.io/needdoliprane/unleash:sha-7db1ab01@sha256:e00b9aad…` (**Docker Scout A 94 %, 0C/0H fixable, 0 déviation supply chain**), vérifié en lecture anonyme (`ANON_RAW_HUB == ANON_RAW_GHCR == e00b9aad…`) et miroité octet-pour-octet (`HARBOR_RAW == e00b9aad…`) vers Harbor DEV (`registry.k8s.home.arpa/dev/unleash:sha-7db1ab01`).
- **Kubernetes DEV & QA** : `pod/unleash-6445946ffd-jrzg8` (DEV) et `pod/unleash-7f8d6d59b7-v5f6p` (QA, public sans `imagePullSecret`, `RUNTIME_HARDENING_OK`) tournent `2/2 Running` sur le même `imageID` `@sha256:e00b9aad…` ; `verify_k8s_unleash.py --env dev` **10/10 PASS** (SSE 78 ms) et `verify_k8s_unleash.py --env qa --compare-dev` **11/11 PASS** (SSE 82 ms).
- **Limite honnête** : `docker scout` local sur le Mac n'a pas pu s'exécuter faute de session `index.docker.io` active dans `docker-credential-desktop` après le `docker logout` antérieur ; la référence exacte `@sha256:e00b9aad…` a passé `docker scout quickview` & `docker scout cves` (`exit 0`) en live dans le run CI `48649072524`.
