# g0031-quick-test-pack-and-k8s-e2e — Quick Test Pack Local Multi-Entreprises (`INV-032`), Provisionnement Keycloak 18 comptes (Local/DEV/QA), `QUICK_TEST.local.md` & Campagne E2E Complète

- Statut : in_progress
- Demandé : 2026-12-10T21:37:44Z par l'utilisateur ; outil : Antigravity
- Branche : `goal/g0031-quick-test-pack-and-k8s-e2e` ; base : `dev@55482841`
- Worktree isolé : `.claude/worktrees/g0031-quick-test-pack-and-k8s-e2e`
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
- [ ] Phase 4 : `playwright.config.ts` étendu + `prettier`/`tsc`/`eslint` verts ; campagnes complètes Local + K8s DEV + K8s QA + Playwright live 100 % PASS ; non-régression `ovtp-ops/scripts/verify.py` 10/10 PASS ; dossier `.claude/` `0 errors`, SPDX & `tools` unittest verts ; fusion `--no-ff` sur `dev`, push `origin/dev`, worktree retiré.

## Hors périmètre

- Modification des realms `ai-guard`, `aifm`, `hector`, des clés CA, des volumes PostgreSQL ou des namespaces K8s hors `unleash`.
- Appels LLM payants (`UNLEASH_LIVE_TESTS=0`), écriture sur `main`, force-push, exposition de secret dans Git/logs/`HANDOFF.md` (`INV-052`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Phase 1 | Sync realm `unleash` 18+2 comptes (`ovtp-ops`, Local/DEV/QA) | `/Volumes/personal_folder/ovtp-ops/scripts/{sync-realm-unleash,provision,provision-k8s-keycloak}.py`, `ovtp-ops/HANDOFF.md` | — | `implementer` | `strong` | `py_compile`, `sync-realm-unleash.py` ×2, `verify.py`, `verify-k8s-keycloak.py` | done |
| Phase 2 | Stack locale 9/9 healthy (`:17432`, `:17434`, `:17435`) & amorçage | `deploy/web/compose.ovtp-ops*.yaml`, `tools/e2e/{stage_ovtp_ops_stack,setup_quick_test_pack}.py` | Phase 1 | `implementer` | `strong` | 9/9 `Up (healthy)`, `INV-032`, HTTPS 200 & seed idempotent Local/DEV/QA | done |
| Phase 3 | `.gitignore`, `QUICK_TEST.local.md` (`0600`) & `verify_quick_test_pack.py` | `.gitignore`, `tools/e2e/{generate_quick_test_doc,verify_quick_test_pack}.py`, `QUICK_TEST.local.md` (gitignored) | Phase 2 | `implementer` | `strong` | `stat 600`, `git status` clean, `verify_quick_test_pack.py --env {local,dev,qa}` PASS | done |
| Phase 4 | Playwright multi-cibles, campagnes E2E Local/DEV/QA, validation & intégration `dev` | `apps/gui-renderer/playwright.config.ts`, `apps/gui-renderer/e2e/**`, `HANDOFF.md`, `.claude/state/**` | Phase 3 | `integrator` | `strong` | Suites Local + DEV + QA + Playwright PASS, `validate.py` `0 errors`, merge `dev` | in_progress |

### Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Phase 4 (Campagnes E2E Local/DEV/QA + Playwright + clôture) | Suites E2E complètes + Playwright live Local/DEV/QA 100 % PASS, dossier `0 errors`, fusion `dev` & push `origin/dev` | Agent généraliste (`goal/g0031-quick-test-pack-and-k8s-e2e`) |

## Résultat

*(En cours d'exécution — Phase 1 démarrée.)*
