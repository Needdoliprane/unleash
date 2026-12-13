# g0026-p2-p3-p4-polish — Résolution des constats P2/P3/P4 post-certification V1

- Statut : done
- Demandé : 2026-12-09T19:10:05Z par l'utilisateur ; outil : Antigravity (swarm multi-agents)
- Clôturé : 2026-12-09T20:37:00Z (sign-off indépendant `@qa-p2` #73 + validation `@coordinator` #74)
- Branche : `goal/g0026-p2-p3-p4-polish` ; base : `dev@4e319f8c` (`4e319f8c`)
- Worktree isolé : `.claude/worktrees/g0026-p2-p3-p4-polish` (zéro écriture sur `deploy/k8s/`)
- Options : merge=après contre-audit indépendant `@qa-p2`, dry-run=non

## Objectif reformulé

Clôturer l'ensemble des constats résiduels P2, P3 et P4 recensés lors de la certification V1 ([`.claude/audits/V1_AUDIT_CERTIFICATION.md`](../../../audits/V1_AUDIT_CERTIFICATION.md)) sans aucune régression de sécurité, souveraineté ou parité :
1. **F-FUNC-04a [P2]** : Étendre la sonde passive `TestProviderProfile(phase=Inventory)` au-delà d'Ollama (`/api/tags`) aux endpoints OpenAI-compatibles locaux/auto-hébergés/cloud (`.../v1/models`, OpenRouter `/api/v1/models`, préfixes sûrs, `ProviderTlsConfig` CA privée/mTLS, garde DNS anti-IMDS/SSRF, `SecretRef` Bearer / `CustomHeader` / `None` auto-hébergé) et natifs Google Gemini (`/v1beta/models` strictement via en-tête `x-goog-api-key`, zéro `?key=`), en préservant strictement `model_policy=forbidden` et `local_only`.
2. **F-FUNC-04b [P2]** : Initialiser un subscriber `tracing` sûr sur `stderr` uniquement dans `unleashd` (défaut `info`, respect `RUST_LOG`, journaux démarrage/prêt/arrêt zéro secret `INV-052`) et `unleash` (défaut `warn` hors `RUST_LOG` et `info` pour `unleash web serve`, sortie `stdout` `--json` 100 % pure).
3. **F-SC-02 [P2]** : Atteindre 100 % de couverture `SPDX-License-Identifier: Apache-2.0` (`python3 -B tools/generate_sbom.py --check-spdx` → 0 fichier manquant) sur `crates/`, `tools/` (`@rust-p2`) et `apps/gui-renderer/src/` (`@ui-p3`).
4. **P3/P4 UI Polish (`@ui-p3`)** : Polissage chirurgical `apps/gui-renderer/` (chart `BudgetAllocationChart` 1 ligne sans retour, `TechnicalDetails` chevron unique, TopBar desktop `1440px` lisible sans bruit `État Git inconnu`, contrastes Dark mode).

## Rattachement

Jalon : Post-certification V1 polish P2/P3/P4 (`ADR-14`, `ADR-27`, `ADR-28`) — Features : F001, F012, F015, F016, F017 — Invariants : INV-026, INV-032, INV-046, INV-049, INV-052, INV-054, INV-055.

## Critères de terminé

- [x] **F-FUNC-04a** : Tests RED→GREEN unitaires et intégration PASS (Ollama `/api/tags`, OpenAI-compat / OpenRouter `/api/v1/models`, self-hosted CA privée PEM + `CustomHeader`/`None`, Gemini `/v1beta/models` via `x-goog-api-key`, refus `local_only` / `model_policy=forbidden` / `?key=`)
- [x] **F-FUNC-04b** : Initialisation `tracing` `stderr`-only dans `unleashd` et `unleash` + tests de régression (`stderr` non vide, 0 secret `INV-052`, `stdout` `--json` pur)
- [x] **F-SC-02** : `python3 -B tools/generate_sbom.py --check-spdx` → **100 % PASS (0 fichier manquant, `1212/1212`)**
- [x] **P3/P4 UI** : `pnpm format:check && pnpm lint && pnpm typecheck && pnpm audit && pnpm test && pnpm build` → PASS (64/64 suites, 513/513 tests, 0 warn, 0 vuln) + QA visuelle navigateur `after-p3/` 50 PNGs 0 défaut (`@qa-p2` #73 + `@coordinator` #74)
- [x] `cargo +1.94.1 fmt --all -- --check` → PASS (0 diff)
- [x] `cargo +1.94.1 clippy --locked --workspace --all-targets --all-features -- -D warnings` → PASS (0 erreur/warning)
- [x] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --workspace --no-deps` → PASS (0 warning)
- [x] `cargo +1.94.1 test --locked --workspace --all-features` (`UNLEASH_LIVE_TESTS=0`) → PASS (**318 suites, 2 375 passed, 0 failed, 103 ignored**, `ts-rs` 0 drift, 4 binaires release compilés)
- [x] `cargo deny --all-features check` & `python3 -B tools/generate_sbom.py --check` → PASS (`advisories ok, bans ok, licenses ok, sources ok`, SBOM & licences OK)
- [x] `python3 -B tools/design-package/validate.py .` → `0 errors` & `current_state.py --check .` → PASS
- [x] Sign-off indépendant `@qa-p2` (#73 : stack live `unleash-ovtp-ops` 3/3 Healthy, `docker logs unleashd` 3 lignes `INFO` `stderr` / 0 secret, `ovtp-ops` ALL PASS, `E2E-01..09` 9/9, `E2E-10..13` 4/4, 50 PNGs `after-p3/` 0 défaut)

## Hors périmètre

- `deploy/k8s/` (aucune modification).
- Dépôts frères (`ovtp-ops`, `ai-guard`, `ovpt-aifm`, `ovpt-hector`).
- Appels payants (`UNLEASH_LIVE_TESTS=0`), push sur `main`, tag ou release.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- |
| t00 | Setup worktree `g0026`, `goal.md`, `HANDOFF.md` | `HANDOFF.md`, `.claude/state/goals/g0026-p2-p3-p4-polish/goal.md` | — | `rust-p2` | `git worktree list`, annonce `@all` | done |
| t01 | **F-FUNC-04a** — Sonde passive `Inventory` OpenAI-compat / OpenRouter / Self-Hosted CA-mTLS / Gemini (`x-goog-api-key`) | `crates/unleash-{protocol,model-router,store,daemon}/**` | t00 | `rust-p2` | Tests RED→GREEN + `clippy`/`doc` | done |
| t02 | **F-FUNC-04b** — Subscriber `tracing` `stderr`-only `unleashd` & `unleash` + logs cycle de vie zéro-secret | `crates/unleash-{platform,daemon,cli}/**` | t00 | `rust-p2` | Tests `stderr`/`stdout` + `INV-052` | done |
| t03 | **F-SC-02 (hors GUI)** — En-têtes SPDX `Apache-2.0` sur `crates/` & `tools/` | `crates/**/*.rs`, `tools/**/*.py` | t01, t02 | `rust-p2` | `--check-spdx` (`1212/1212`) + `cargo fmt --check` | done |
| t04 | **P3/P4 UI + F-SC-02 (GUI)** — Polish visuel `apps/gui-renderer/` + SPDX TS/TSX | `apps/gui-renderer/**` | t00 | `ui-p3` | `pnpm` full gate + `--check-spdx` (#58/#59) | done |
| t05 | Contre-audit indépendant complet & QA navigateur `after-p3/` | lecture seule + captures `after-p3/` | t01–t04 | `qa-p2` | Rust 2 375/2 375, UI 513/513, SPDX 1212/1212, `ts-rs` 0 drift, E2E 9/9+4/4, 50 PNGs (#73) | done |
| t06 | Consolidation rapport, dossier `.claude/` & intégration `dev` | `HANDOFF.md`, `.claude/audits/V1_AUDIT_CERTIFICATION.md`, `.claude/state/**` | t05 | `rust-p2` | `validate.py` 0 errors, merge `--no-ff` `dev`, CI verte | done |
