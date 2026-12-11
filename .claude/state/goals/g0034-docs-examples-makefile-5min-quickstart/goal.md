# g0034-docs-examples-makefile-5min-quickstart — Documentation, Exemples & Makefile complet (« Prise en main en 5 min »)

- Statut : done
- Demandé : 2026-12-11T11:55:48Z par l'utilisateur ; outil : Antigravity
- Branche : goal/g0034-docs-examples-makefile-5min-quickstart ; base : dev@372520e0
- Worktree isolé : `.claude/worktrees/g0034-docs-examples-makefile-5min-quickstart`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Livrable 1 — `Makefile` complet portable macOS + Linux & outillage `tools/make/`** :
   - 4 groupes auto-documentés (`.DEFAULT_GOAL := help`, aide lisible sur 1 écran) :
     1. Démarrage express (5 minutes) : `help`, `doctor`, `build`, `seed`, `quickstart`.
     2. Modes de déploiement : `up`, `up-tui`, `up-web-docker` (via `deploy/web/compose.local.yaml`), `up-oidc`, `up-mysql` (frontière ADR-21 + `t_f001_006_startup_barrier`), `up-nats` (SSE `/api/v1/events` + qualification `worker_missions_v2_batch` ADR-26), `up-guard` (`GuardPort v1.1`), `up-k8s-dev` / `k8s-dry-run`.
     3. Exemples, Démos & Vérifications : `demo`, `demo-workflow LEVEL=simple|intermediate|complete|complex`, `test-quick`, `example-*` (8 cibles), `examples-all`, `examples-check`.
     4. Exploitation, Logs & Nettoyage : `status`, `logs`, `backup`, `down`, `down-all`, `reset CONFIRM=1` (strictement cantonné à `$(DATA_ROOT)` et conteneurs/volumes Unleash).
2. **Livrable 2 — `examples/` complet (index + 8 exemples exécutables)** :
   - `examples/README.md` et `examples/01..08` (chacun avec `README.md`, fichiers JSON/TOML validés contre `unleash`/`unleashd`, et `run.sh` supportant `--check` et exécution réelle).
3. **Livrable 3 — Refonte `README.md` + Création de `docs/` complet + Captures assainies (`docs/assets/`)** :
   - `README.md` V1 avec démarrage 5 min, schéma Mermaid, tableau décisionnel et captures PNG assainies (`docs/assets/*.png`) sans toucher `LIRE-MOI.md`, `SYNTHESE.md` ni `CHECKSUMS.sha256`.
   - `docs/{README,quickstart,workflows,providers,automations-and-agents,web-and-oidc,ai-guard-integration,deployment,troubleshooting}.md` en français, zéro chemin absolu personnel, zéro secret (`INV-052`), 0 lien mort.
   - Mise à jour `.dockerignore` et test automatisé `tools/test_docs_and_examples.py`.
4. **Vérification de bout en bout & intégration** :
   - Exécution réelle et chronométrée de tous les objectifs (`make help`, `doctor`, `quickstart`, `status`, `demo`, `demo-workflow` 4 niveaux, `test-quick`, `backup`, `down`, `up-mysql`, `up-nats`, `up-guard`, `up-web-docker`, `k8s-dry-run`, `examples-check`, `examples-all` dont OpenAI live clé en RAM & GuardPort v1.1).
   - Gates dépôt (`cargo fmt`, `clippy`, `validate.py`, `generate_sbom.py --check-spdx`, `unittest discover -s tools`), contrôle non-impact `ovtp-ops`, clôture `HANDOFF.md` et intégration `--no-ff` sur `dev`.

## Rattachement

Jalon : Prise en main V1, Expérience Développeur & Documentation Complète — Features : F001–F019 — Invariants : INV-032, INV-046, INV-052.

## Critères de terminé

- [x] Livrable 1 : `Makefile`, `tools/make/*`, `deploy/web/compose.local.yaml` créés, portables macOS/Linux, vérifiés en exécution réelle.
- [x] Livrable 2 : `examples/README.md` + `examples/01..08/{README.md,*,run.sh}` validés `--check` et exécutés réellement (dont OpenAI live & GuardPort v1.1).
- [x] Livrable 3 : `docs/assets/*.png` inspectés visuellement, `README.md` refondu (`LIRE-MOI.md`/`SYNTHESE.md`/`CHECKSUMS.sha256` intacts), 9 guides `docs/*.md` sans lien mort, `.dockerignore` mis à jour, `tools/test_docs_and_examples.py` vert.
- [x] Zéro chemin personnel (`/Volumes/personal_folder`, `/Users/`, `/Volumes/Home/`) ni secret dans les livrables ; gates Rust/SPDX/`tools`/`design-package` vertes ; non-impact `ovtp-ops` ; intégration `--no-ff` sur `dev` & push `origin/dev`.

## Hors périmètre

- Modification de `LIRE-MOI.md`, `SYNTHESE.md` ou de la logique métier applicative dans le `Makefile` (`INV-032`).
- Altération de `ovtp_ops_pg_data` ou des piles externes (`ovtp-ops`, `ai-guard`, `ovpt-aifm`, K8s DEV/QA).
- Exposition de secrets (`.env`, trousseau OS) ou de chemins personnels dans Git (`INV-052`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T1 | Cadrage, worktree isolé, captures `docs/assets/` & contrat CLI/IPC | `.claude/state/goals/g0034-*/`, `docs/assets/*.png`, `HANDOFF.md` | — | `coordinator` | `standard` | Worktree créé, 4 PNG inspectées visuellement | done |
| T2 | `Makefile`, helpers `tools/make/` & `deploy/web/compose.local.yaml` | `Makefile`, `tools/make/*`, `deploy/web/compose.local.yaml` | T1 | `implementer` | `strong` | `make help/doctor/quickstart/demo/test-quick/down/up-*` exécutés | done |
| T3 | Index & 8 exemples exécutables `examples/01..08` | `examples/**` | T1 | `implementer` | `strong` | `--check` + exécution réelle 8/8 (OpenAI RAM + GuardPort v1.1) | done |
| T4 | Refonte `README.md`, 9 guides `docs/*.md`, `.dockerignore` & test CI `tools/test_docs_and_examples.py` | `README.md`, `docs/**`, `.dockerignore`, `tools/test_docs_and_examples.py` | T1, T2, T3 | `implementer` | `standard` | `unittest`, 0 lien mort, 0 chemin personnel, `test_container_hardening` | done |
| T5 | Vérification bout en bout chronométrée, gates dépôt & intégration `dev` | `HANDOFF.md`, `.claude/state/**` | T2, T3, T4 | `verifier` | `strong` | Toutes gates vertes, 0 régression `ovtp-ops`, merge `--no-ff` + push | done |
