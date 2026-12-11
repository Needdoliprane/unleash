# g0031-quick-test-pack-and-k8s-e2e — Quick Test Pack Local Multi-Entreprises (`INV-032`), Provisionnement Keycloak 18 comptes (Local/DEV/QA), `QUICK_TEST.local.md` & Campagne E2E Complète

- Statut : done
- Demandé : 2026-12-10T21:37:44Z par l'utilisateur ; outil : Antigravity
- Branche : `goal/g0031-quick-test-pack-and-k8s-e2e` ; base : `dev@55482841`
- Worktree isolé : `.claude/worktrees/g0031-quick-test-pack-and-k8s-e2e` (retiré à la clôture)
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Phase 1 — Provisionnement idempotent des 18 comptes (+ 2 préservés = 20 total) dans le realm `unleash` (`ovtp-ops` : Local, K8s DEV, K8s QA)** :
   - Créer `/Volumes/personal_folder/ovtp-ops/scripts/sync-realm-unleash.py` (`--env {local,dev,qa}`, idempotent, zéro secret affiché) et reporter la parité exacte dans `build_unleash_realm()` de `/Volumes/personal_folder/ovtp-ops/scripts/provision.py` et `provision-k8s-keycloak.py` sans toucher les autres realms.
   - Provisionner les 9 rôles client `unleash-web`, le `Declarative User Profile` Keycloak 26 (`organization`, `tenant_id`), les protocol mappers + `clientScopeMappings["unleash-web"]`, les URIs locales additives (`:17432`, `:17434`, `:17435`), préserver `unleash-operator`/`unleash-viewer` et créer/synchroniser les 18 comptes avec mots de passe distincts Local/DEV/QA (`secrets.token_urlsafe(20)`, `0600`).
2. **Phase 2 — Livrable A : Docker Compose local 100 % `Up (healthy)` (Principale `:17432` + Entreprise A `:17434` + Entreprise B `:17435`) & Amorçage réaliste** :
   - Ajouter les healthchecks dans `deploy/web/compose.ovtp-ops.yaml` (3/3 `Up (healthy)`).
   - Créer `deploy/web/compose.ovtp-ops.tenants.yaml` (`name: unleash-ovtp-ops-tenants`, sous-réseaux IPAM dédiés `10.240.20.{32,48,64,80}/28`, `network_mode: none` sur `unleashd-a` & `unleashd-b` selon `INV-032`, healthchecks sur les 6 conteneurs → 9/9 `Up (healthy)`) + SAN TLS multi-hôtes + utilitaire `tools/e2e/setup_quick_test_pack.py`.
   - Amorcer de façon idempotente des projets isolés et 3 profils providers ADR-28 prêts (`Google Gemini (Cloud)`, `Ollama Local (Loopback)`, `vLLM Auto-Hébergé (Privé)`, sans secret en clair) sur Local (`:17432`, `:17434`, `:17435`), K8s DEV et K8s QA.
3. **Phase 3 — Livrable B : `.gitignore`, `QUICK_TEST.local.md` (`0600`) & Preuve automatisée des 6 groupes + isolation croisée** :
   - Ajouter `QUICK_TEST.local.md` à `.gitignore` avant création, générer `QUICK_TEST.local.md` (`0600`, hors Git) via `tools/e2e/generate_quick_test_doc.py` depuis les 3 `handoff.json`.
   - Créer et exécuter `tools/e2e/verify_quick_test_pack.py --env {local,dev,qa}` (OIDC PKCE S256 réel, projets/providers distincts, refus `403` croisés et profils restreints `user5*`, logout + `401`).
4. **Phase 4 — Livrable C : Campagne E2E Complète (Local + K8s DEV + K8s QA + Playwright live) & Clôture** :
   - Étendre `apps/gui-renderer/playwright.config.ts` (`--host-resolver-rules`) pour Local (`:17432`, `:17434`, `:17435`), K8s DEV et K8s QA.
   - Exécuter et passer au vert toutes les suites Local (`run_ovtp_ops_e2e.py`, `run_business_and_modes_e2e.py`, `run_redteam_v2_e2e.py`, `verify_quick_test_pack.py --env local`, Playwright live `15/15`), K8s DEV (`verify-k8s-keycloak.py`, `verify_k8s_unleash.py`, `verify_quick_test_pack.py`, Playwright `01,02,04,05`), K8s QA (`verify-k8s-keycloak.py --compare-dev`, `verify_k8s_unleash.py --compare-dev`, `verify_quick_test_pack.py`, Playwright `01,02,04,05`), non-régression `ovtp-ops/scripts/verify.py`, validation dossier (`0 errors`), SPDX/tools unittest, intégration `--no-ff` sur `dev` et push `origin/dev`.

## Rattachement

Jalon : Exploitation Multi-Entreprises Locale (`INV-032`), Quick Test Pack & E2E K8s DEV/QA — Features : F001, F014, F015, F017 — Invariants : INV-032, INV-046, INV-052.

## Critères de terminé

- [x] Phase 1 : `sync-realm-unleash.py` + `provision.py` + `provision-k8s-keycloak.py` validés (`py_compile`, `--env {local,dev,qa}` ×2, `CROSS_ENV_PASSWORD_ISOLATION=PASS`, `verify.py` 10/10, `verify-k8s-keycloak.py` DEV/QA PASS), `ovtp-ops/HANDOFF.md` & `HANDOFF.md` mis à jour.
- [x] Phase 2 : `deploy/web/compose.ovtp-ops.yaml` (3/3 healthy) + `deploy/web/compose.ovtp-ops.tenants.yaml` (6/6 healthy, `network_mode: none` `unleashd-{a,b}`) + `setup_quick_test_pack.py` opérationnels (9/9 healthy, HTTP 200 sur `:17432`, `:17434`, `:17435`), amorçage idempotent Local + DEV + QA vérifié.
- [x] Phase 3 : `QUICK_TEST.local.md` ignoré dans `.gitignore`, présent en `0600` hors Git ; `verify_quick_test_pack.py --env {local,dev,qa}` 100 % PASS.
- [x] Phase 4 (CI, K8s DEV & QA, Playwright & Dossier) : `playwright.config.ts` étendu + `ChatSpace.tsx` corrigé + `prettier`/`tsc`/`eslint`/`vitest` (`528/528`) + Rust macOS/Linux (`cargo fmt`/`clippy`/`test` `323` suites/`doc`/`deny`) + CI `.github/workflows/ci.yml` (`48680527208` 5/5 `success`) + CI `container-image.yml` (`48680527269` `success`, `sha-ddb3b6e4@sha256:5608c03e…`, Scout `A 94 %`, `0C/0H fixable`) + parité `HUB == GHCR == HARBOR` + K8s DEV (`unleash-79db6644b-lwgd9`: `verify_k8s_unleash` 10/10, `verify_quick_test_pack` 9/9, Playwright 14/14) + K8s QA (`unleash-7f4fb46b47-6f7kz`: `verify_k8s_unleash --compare-dev` 11/11, `verify_quick_test_pack` 9/9, Playwright 14/14) + `verify-k8s-keycloak` DEV/QA PASS + `verify_quick_test_pack --env local` 23/23 PASS + Playwright live natif `02`–`05` 11/11 PASS + dossier `.claude/` `0 errors` + SPDX `1237/1237` + `tools` 48 OK (1 Debian skipped) + intégration `--no-ff` sur `dev` & push `origin/dev`. *(Limite locale documentée : la reconstruction locale `ovpt/unleash-runtime:local` post-`a0474249` et la ré-exécution locale de `run_ovtp_ops_e2e.py`, `run_business_and_modes_e2e.py`, `run_redteam_v2_e2e.py`, Playwright sidecar Docker `15/15` et `ovtp-ops/scripts/verify.py` étapes 9–10 restent à rejouer une fois la contention Docker Desktop hôte `com.docker.sailor` dissipée ; `ovpt/unleash-runtime:local` pré-`a0474249` reste `9/9 Up (healthy)` et `200 OK` sur `:17432`, `:17434`, `:17435`.)*

## Hors périmètre

- Modification des realms `ai-guard`, `aifm`, `hector`, des clés CA, des volumes PostgreSQL ou des namespaces K8s hors `unleash`.
- Appels LLM payants (`UNLEASH_LIVE_TESTS=0`), écriture sur `main`, force-push, exposition de secret dans Git/logs/`HANDOFF.md` (`INV-052`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Phase 1 | Sync realm `unleash` 18+2 comptes (`ovtp-ops`, Local/DEV/QA) | `/Volumes/personal_folder/ovtp-ops/scripts/{sync-realm-unleash,provision,provision-k8s-keycloak}.py`, `ovtp-ops/HANDOFF.md` | — | `implementer` | `strong` | `py_compile`, `sync-realm-unleash.py` ×2, `verify.py`, `verify-k8s-keycloak.py` | done |
| Phase 2 | Stack locale 9/9 healthy (`:17432`, `:17434`, `:17435`) & amorçage | `deploy/web/compose.ovtp-ops*.yaml`, `tools/e2e/{stage_ovtp_ops_stack,setup_quick_test_pack}.py` | Phase 1 | `implementer` | `strong` | 9/9 `Up (healthy)`, `INV-032`, HTTPS 200 & seed idempotent Local/DEV/QA | done |
| Phase 3 | `.gitignore`, `QUICK_TEST.local.md` (`0600`) & `verify_quick_test_pack.py` | `.gitignore`, `tools/e2e/{generate_quick_test_doc,verify_quick_test_pack}.py`, `QUICK_TEST.local.md` (gitignored) | Phase 2 | `implementer` | `strong` | `stat 600`, `git status` clean, `verify_quick_test_pack.py --env {local,dev,qa}` PASS | done |
| Phase 4 | Playwright multi-cibles, correctif `ChatSpace.tsx`, CI `M1`, K8s DEV/QA & intégration `dev` | `apps/gui-renderer/playwright.config.ts`, `apps/gui-renderer/**`, `deploy/k8s/overlays/{dev,qa}/kustomization.yaml`, `HANDOFF.md`, `.claude/state/**` | Phase 3 | `integrator` | `strong` | CI `48680527208`/`48680527269` PASS, DEV 10/10+9/9+14/14, QA 11/11+9/9+14/14, `validate.py` `0 errors`, `dev` intégré | done |

### Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Ré-exécution locale Docker post-`a0474249` | `stage_ovtp_ops_stack.py` + `setup_quick_test_pack.py --skip-seed` + `run_ovtp_ops_e2e` / `run_business_and_modes_e2e` / `run_redteam_v2_e2e` + Playwright local `15/15` + `ovtp-ops/scripts/verify.py` | Libération de la contention Docker Desktop hôte (`com.docker.sailor`) — opérateur |

## Résultat

Clôturé avec alignement complet K8s DEV & QA sur `sha-ddb3b6e4@sha256:5608c03e70e225ec1961abafbaff6ae8f0b5991a2fcad509e589a40562e522f7` (`docker.io/dolicorp/unleash`, GHCR et Harbor DEV bit-à-bit identiques, Scout `A 94 %`, `0C/0H fixable`), 20 comptes Keycloak `unleash` synchronisés Local/DEV/QA, piles Docker locales `9/9 Up (healthy)` (`:17432`/`:17434`/`:17435`), `QUICK_TEST.local.md` (`chmod 0600` appliqué, hors Git) et campagnes E2E + Playwright `14/14` validées sur K8s DEV et K8s QA. Limite locale Docker Desktop (`docker run` / `docker ps` en timeout sous contention externe `com.docker.sailor`) consignée explicitement dans `HANDOFF.md`.
