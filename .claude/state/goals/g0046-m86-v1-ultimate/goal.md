# g0046-m86-v1-ultimate — Mandat Actif 86 : Clôture `RES-014`, Matrice E2E Intégrale & Campagne Vidéo 1080p Zéro Triche (`56/56`)

- Statut : in_progress
- Demandé : 2026-12-17T01:05:00+01:00 par l'utilisateur ; outil : Antigravity (`/goal /swarm /boost`)
- Branche : `feat/m86-res014-full-e2e-v1` ; base : `dev@f400c3602f8c1e13a3e5388bfd675b907cf02332`
- Worktree unique : `.claude/worktrees/g0046-m86-v1` (worktree temporaire `.claude/worktrees/g0046-m86-demos` & branche `feat/m86-demos` déjà cherry-pickés et purgés)
- Sources canoniques (lecture seule stricte, `.patch` uniquement, zéro merge `wt-*`) :
  - Audit « Résilience » (`resilience-20261216`) : `preflight.py unleash --json` → `action: CHECK_PATCHES`, `matched: 4/5`, `mail: ["series/unleash/RES-014.patch"]` (SHA-256 `364e0f024433d0827997af3ec05ce7b9314635241cc7cef0a573293315732660` ; `BARB-008` + `PREC-003/013/014` déjà intégrés sur `dev@f400c360`)
  - Contrat réel `ovpt-aifm` C12 (`ASTRA-030` `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id=...`)
- Escalades honnêtes consignées en tête de `docs/V1-SIGN-OFF-REPORT.md` :
  - `OPENROUTER_API_KEY` absente sur le poste (zéro mock : configuration UI OpenRouter + rejet réel HTTP `401` sur clé invalide + 3e fournisseur fonctionnel Ollama `smollm2:135m` & `/v1/chat/completions`)
  - Interface `apps/gui-renderer` 100 % française native en V1 (i18n EN post-V1)
  - Podman local `6.2.0` (`libkrun`, `rootless=false`, `arch=arm64`) documenté honnêtement

## Critères de terminé (Mandat 86 §0–§3)

- [x] **Phase 1 — `RES-014` (P2) & durcissements ciblés (`RED → GREEN`)** :
  - `935b3cdb` : `RES-014.patch` exact + test réel WAL sur disque + `shutdown()`/`open()` (`t_res_014_normalize_replay_after_wal_reopen_and_edit`).
  - `b02a14ad` : `BUG-M86-01` (P1) — propagation de `actor_id` dans `GetDaemonStatus` / `execute_query_as_operator` / `handle_query_operation` / `ProviderSetupWizard.tsx` (corrige le 404 *« Mandat d'effet fournisseur introuvable »* en sessions web distantes `oidc:`/`password:`/`otp:`/`proxy:`/`aiguard:`).
  - `BUG-M86-02` (P1, découvert par le tournage zéro-triche `03`/`level-4`) : champ optionnel *« Données d’entrée (facultatif) »* (objet JSON validé inline → `CreateRun.payload.inputs`) dans `WorkflowRunPreparationFields.tsx` / `WorkflowRunCreateForm.tsx` pour démarrer les workflows `for_each` (`/input/items`) depuis l'UI sans HTTP `400`.
  - `355d59e4` : alignement `ASTRA-030` (`unleash-aifm-bootstrap`) sur la route C12 réelle `ovpt-aifm` (`GET .../shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id=...`, `aifm.worker-attempt-receipt-status.v2`, `X-AIFM-Receipt-SHA256`, `Cache-Control: no-store`, anti-substitution `current_attempt_id`, `.claude/specs/worker-missions-v2.md` mis à jour).
  - `5d8ea0ca` : `Obs-M76-05` — alignement `OIDC_ERROR_PAGE_CSS` sur la charte OVPT §0 (`#FAFAF8`/`#E2F471`/`#5555FF` clair, `#151713`/`#E2F471`/`#8A8AFF` sombre, `box-shadow:none`).
  - `e59d48b0` : stabilisation de 2 tests daemon sous contention CI NAS (`ManualClock` + `OP_TIMEOUT = 30s`).
  - `deploy/k8s/Dockerfile` : cache-bust `ARG DEBIAN_SEC_EPOCH=20261217-cve-2026-150246` pour absorber le correctif `shadow` Debian Trixie avant `container-image`.
- [x] **Portes locales workspace Rust & GUI** : `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked` (`370` suites, `2 787 passed`, `0 failed`, `113 ignored`), `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`, `cargo deny check` ; GUI `format:check`, `tsc --noEmit`, `eslint --max-warnings 0`, `vitest` (`75/75`, `599/599`), `vite build` ; audit indépendant `m86-verifier` `SIGN-OFF PASS` (2 remarques mineures corrigées dans `fc1e6333`).
- [ ] **Phase 2 & 3 — Campagne vidéo 1080p fraîche `56/56` Zéro Triche (`AAC 48 kHz` + `h264 High` + `SHOWCASE.html`)** : suppression des raccourcis pré-semés (`02`, `03`, `06`, `level-2`, `level-4`), ajout des démos `49`, `50`, `51`, tournage 100 % frais `56/56`, `HIGHLIGHT_REEL_1080p.mp4` (`26` clips), `verify_demo_campaign.py --expected-count 56` `[PASS]`, `providers-backends-matrix.md` + 12 fichiers maîtres (et miroirs assainis dans `docs/`).
- [ ] **CI NAS, Mono-Build OCI `ASTRA-120` & Qualification Live `DEV == QA`** : PR #15 → `dev` (`ci` `5/5`), `container-image` `6/6` (`0C/0H` fixable, nouvel index `F_m86`), miroir Harbor DEV, pins `deploy/k8s/overlays/{dev,qa,prod-ha}/kustomization.yaml`, DEV & QA `--compare-dev` PASS, `ovpt/unleash-runtime:local` aligné sur `F_m86`, `run_deployments_matrix.py`, `pnpm run test:e2e`, `verify-k8s-interconnect.py`, `verify-k8s-ha.py --audit-only --env qa`, `verify-k8s-logs.py --env qa`, re-tournage démos K8s `20` & `51` contre `F_m86`.
- [ ] **Revue visuelle & co-signature `m86-verifier`, clôture `dev` & promotion `--ff-only` `dev → main`** (**0 tag `v1.0.0`** sans accord explicite de Louis), nettoyage Git/worktree systématique.
