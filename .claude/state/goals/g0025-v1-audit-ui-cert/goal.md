# g0025-v1-audit-ui-cert — Audit V1 exhaustif, Refonte UI/UX 2026 & Certification GO/NO-GO

- Statut : done
- Demandé : 2026-12-09T15:04:43Z par l'utilisateur ; outil : Antigravity (swarm multi-agents)
- Terminé : 2026-12-09T17:18:00Z (`2026-12-09T18:18:00+01:00`)
- Branche : `goal/g0025-v1-audit-ui-cert` ; base : `dev@8aad71dc` (`8aad71dc5c778a646cd39859a7bf54a72de726bd`)
- Worktree isolé : `.claude/worktrees/g0025-v1-audit-ui-cert` (coexistant en parallèle avec `.claude/worktrees/g0024-k8s-dev-qa`, zéro écriture sur `deploy/k8s/`)
- Options : merge=en attente arbitrage coordinateur, dry-run=non

## Objectif reformulé

Conduire un audit zéro-confiance et une remédiation complète d'OVPT Unleash sur les 6 axes de certification V1 distribuable (Sécurité zéro compromis, Fonctionnalités & fournisseurs `ADR-28`, Robustesse & chaos testing réel, Refonte UI/UX 2026, Soudures inter-produits / Supply Chain / Day-0-Day-2, Chasse aux faux verts & faux câblages), validés par contre-audit indépendant complet avec captures navigateur AVANT/APRÈS et rapport final `.claude/audits/V1_AUDIT_CERTIFICATION.md`.

## Rattachement

Jalon : Certification V1 globale (post-M7, `ADR-24`..`ADR-28`) — Features : F001–F019 — Invariants : INV-001..INV-065 (focus `INV-026`, `INV-032`, `INV-035`, `INV-046`, `INV-052`, `INV-054`).

## Critères de terminé

- [x] `cargo +1.94.1 fmt --all -- --check` → PASS (0 diff, banc Docker Linux ARM64 `unleash-bench-m4b-20261125`)
- [x] `cargo +1.94.1 clippy --workspace --all-targets --all-features --locked -- -D warnings` → PASS (0 error, 0 warning)
- [x] `RUSTDOCFLAGS="-D warnings" cargo +1.94.1 doc --locked --workspace --no-deps` → PASS (0 warning)
- [x] `cargo +1.94.1 test --workspace --all-features --locked` → PASS (**315 suites, 2 364 passed, 0 failed, 103 ignored**)
- [x] `cargo deny --all-features check` → PASS (`advisories ok, bans ok, licenses ok, sources ok`)
- [x] `pnpm format:check && pnpm lint && pnpm typecheck && pnpm audit && pnpm test && pnpm build` → PASS (**64/64 suites, 513/513 tests**, 0 warning, **0 vulnérabilité**)
- [x] `python3 -B tools/generate_sbom.py --check` → PASS (`sbom.cdx.json` 1 209 composants + `THIRD-PARTY-LICENSES` à jour)
- [x] `python3 -B tools/design-package/validate.py .` → PASS (`0 errors`, 1 warn optionnel `jsonschema`)
- [x] `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` → PASS (**10/10 PASS**)
- [x] `python3 -B tools/e2e/run_ovtp_ops_e2e.py` & `python3 -B tools/e2e/run_business_and_modes_e2e.py` sur stack release reconstruite → PASS (**9/9 PASS** + **4/4 PASS**)
- [x] Captures navigateur réelles AVANT (51 PNGs) / APRÈS (50 PNGs) (`1440×900`, `768×1024`, `390×844` + Dark mode) inspectées visuellement et approuvées 5/5 critères `ovtp-ui-2026` par `verifier-browser` (#43)
- [x] `.claude/audits/V1_AUDIT_CERTIFICATION.md` livré avec **`TAMPON V1 : GO`** et guide de vérification Louis 15 min

## Hors périmètre

- Travaux Kubernetes DEV/QA en cours sur `.claude/worktrees/g0024-k8s-dev-qa` et `deploy/k8s/`.
- Toute écriture dans les dépôts frères (`ai-guard`, `ovpt-aifm`, `ovpt-hector`, `ovtp-ops`).
- Appels modèles payants (`UNLEASH_LIVE_TESTS=0`), push sur `main`, tag ou release.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- |
| t00 | Setup worktree `g0025`, `goal.md`, `HANDOFF.md` | `HANDOFF.md`, `.claude/state/goals/g0025-v1-audit-ui-cert/**` | — | `scribe-seams` | `git worktree list`, `validate.py` | done |
| t01 | Axe 1 — Audit & remédiation Sécurité + router | `crates/unleash-{web,model-router,guard-adapter,action-broker}/**`, `deploy/web/**` | t00 | `sec-auditor` | 353 tests + `run_ovtp_ops_e2e.py` | done |
| t02 | Axes 2 & 3 — Audit & remédiation Fonctionnel & Résilience | `crates/unleash-{daemon,cli,tui,gui,process-host,harness,browser,store,domain,protocol,client,gui-core}/**` | t00 | `func-resilience` | 1 176 tests + chaos réel + `CHAOS-4c` | done |
| t03 | Axe 4 — Refonte UI/UX 2026 (`apps/gui-renderer`) + polish #42 | `apps/gui-renderer/**` | t00, t05a | `ui-2026` | 513 tests + `build` + `pnpm audit` 0 vuln | done |
| t04 | Axes 5 & 6 — Soudures inter-produits, Supply Chain, SBOM, E2E durcis & Day-0/Day-2 | `qualification/packaging/{sbom.cdx.json,THIRD-PARTY-LICENSES}`, `deploy/web/README.md`, `tools/e2e/{run_ovtp_ops_e2e,run_business_and_modes_e2e,stage_ovtp_ops_stack}.py` | t00 | `scribe-seams` | `verify.py`, `cargo deny`, `generate_sbom.py`, E2E live | done |
| t05a | Phase 1 — Audit visuel navigateur AVANT (51 PNGs) | lecture seule + captures PNG `before/` | — | `verifier-browser` | 51 PNGs inspectés (verdict AVANT : REJECT) | done |
| t05b | Phase 2 — Contre-audit indépendant complet & captures APRÈS (50 PNGs) | lecture seule + captures PNG `after/` | t01–t04 | `verifier-browser` | 2 364 Rust + 513 UI + E2E live + 50 PNGs APRÈS (PASS) | done |
| t06 | Rapport final `.claude/audits/V1_AUDIT_CERTIFICATION.md` & clôture traçabilité | `.claude/audits/V1_AUDIT_CERTIFICATION.md`, `HANDOFF.md`, `.claude/state/current-state.md`, `CHECKSUMS.sha256` | t05b | `scribe-seams` | `validate.py` 0 errors + `current_state.py --check` | done |

## Résultat

**`TAMPON V1 : GO`** — Certifié le `2026-12-09T18:18:00+01:00` dans [`.claude/audits/V1_AUDIT_CERTIFICATION.md`](../../../audits/V1_AUDIT_CERTIFICATION.md).

- **Tous les P0 (7/7) et P1 (12/12 + 3 retouches visuelles Phase 2) corrigés test-first et contre-audités PASS** :
  - Sécurité & Inter-produits : `F-SEC-01` (`GuardPort v1.1` `approval_v1` + `x-unleash-guard-mapping-profile` + `phase1_approval_digest`), `F-SEC-02..06`, `F-OPS-01`, `P0-UI-01` (`display_name`), `P0-UI-02` (page HTML OVPT `403` stylée).
  - Fonctionnalités, Fournisseurs & Chaos : `F-RES-01` (fin du deadlock permanent Ollama 404/500/OOM), `F-FUNC-01` & `F-FUNC-02` (Gemini natif, OpenRouter/préfixes, `CustomHeader`, CA privée/mTLS), `F-FUNC-03`, `F-RES-02` (UDS stale post-restart), `F-RES-03` (zombies `<defunct>` récoltés), `CHAOS-4c` PASS (`285 ms`), `F-FV-04`.
  - UI/UX 2026 : Tailwind CSS v4, `lucide-react`, `recharts` (100 % bundlé hors-ligne, 0 CDN, 0 erreur CSP), 5 graphiques métier Clair/Sombre, 0 UUID brut, `OU Opérateur Unleash`, TopBar desktop mono-ligne `65px` & mobile compacte `160px`, sidebar sombre pleine hauteur, tiroir Inspecteur flottant, `favicon.{svg,ico}`, `BrowseResources` gaté, `pnpm audit` 0 vulnérabilité (`F-SC-01`).
  - Supply Chain, SBOM & Faux Verts E2E : SBOM régénéré (`1 209` composants, 0 copyleft), `F-FV-01..03` durcis dans `tools/e2e/`, `stage_ovtp_ops_stack.py` `--profile release`, guide Day-0/Day-2 dans `deploy/web/README.md`.
- **Preuves Phase 2 indépendantes (`verifier-browser`, #43)** : Rust Linux ARM64 **2 364/2 364 PASS** (`fmt`/`clippy`/`rustdoc`/`cargo deny` + 4 binaires release), Frontend **513/513 PASS** (0 warn, 0 vuln), `ovtp-ops` **10/10 PASS**, `run_ovtp_ops_e2e.py` **9/9 PASS**, `run_business_and_modes_e2e.py` **4/4 PASS**, `validate.py` **0 errors**, **50 captures navigateur APRÈS** inspectées visuellement (0 UUID, 0 erreur console/HTTP/CSP, 0px overflow).
- **Frontières V1 documentées honnêtement** : `RemoteProbeRequestBinding.secret_ref_digest` sur sondes HTTPS distantes ; attestation OS-peer Ollama `/api/show` pour chat daemon `LocalOnly` loopback HTTP (les 9 moteurs locaux étant supportés dans `Hector Local Pro` et en HTTPS `SelfHostedPrivate`).
- **Action suivante** : commit et intégration de `goal/g0025-v1-audit-ui-cert` coordonnés par `@coordinator` (en préservant le worktree parallèle `g0024-k8s-dev-qa`).
