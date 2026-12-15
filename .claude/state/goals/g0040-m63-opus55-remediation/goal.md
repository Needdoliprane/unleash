# g0040-m63-opus55-remediation — Reprise Opus 5.5 (5/6) : Vague 1, HA/M46, 5 Plans Neon & Confinement Round 3 (Mandat Actif 63)

- Statut : done
- Demandé : 2026-12-14T22:00:00+01:00 par l'utilisateur ; outil : Antigravity
- Mis à jour : 2026-12-15T10:55:00+01:00
- Branche : `feat/m63-opus55-remediation` (fusionnée via PR #7 `d3760d1f`, branches locale & distante supprimées, worktree pruné de Git) ; intégré sur `dev@642a153e` (+ PR #9 M74) et promu `--ff-only` vers `main` (0 tag `v*`)
- Worktree : `.claude/worktrees/m63-opus55-remediation` (pruné de `git worktree list`)
- Options : merge=oui (`dev` si 100 % gates locaux + CI NAS + DEV PASS ; `main` uniquement si `dev` + CI verte + image OCI/Scout `0C/0H fixable` + QA PASS ; 0 tag `v*` sans accord de Louis), dry-run=non

## Objectif reformulé

Exécuter le Mandat Actif 63 (Unleash — Reprise Opus 5.5 · 5/6) en discipline staff pragmatique RED → GREEN, strictement borné à `/Volumes/personal_folder/Unleash` (zéro écriture ailleurs ni dans le dossier d'audit lecture seule), dans un seul worktree `feat/m63-opus55-remediation` :
- **Lot 1** : rejouer commit par commit les 5 correctifs Vague 1 (`OPUS-001`, `002`, `102`, `106`, `105`) en vérifiant d'abord chaque test RED seul sur `origin/dev@dd7e6296`, avec intégration directe à la source de `OPUS-105` dans la garde issue de `49cec924`.
- **Lot 2** : clore les reprises M46 et le rejet Vague 1 (`OPUS-026`, `OPUS-104`, `OPUS-103` avec `regen.py` + `validate.py` `0 errors`).
- **Lot 3** : exécuter les 5 plans architecturaux Neon (`OPUS-023`, `024`, `025`, `027` côté Unleash U-1..U-4, `191`).
- **Lot 4** : durcissement confinement processus, OIDC & SSRF Round 3 (`OPUS-184..190`).
- **Qualification & Hygiène Git** : portes complètes Rust + Vitest + Python + SPDX/SBOM + `validate.py`, préservation des 8 invariants CI NAS, revue indépendante, PR `dev`, `EN ATTENTE CI` sans attente passive, puis qualification DEV/QA, promotion conditionnelle et nettoyage Git post-merge.

## Critères de terminé

- [x] Lot 1 : `OPUS-001`, `OPUS-002`, `OPUS-102`, `OPUS-106`, `OPUS-105` (RED seul sur `dd7e6296` vérifié avant chaque correctif → GREEN : `44e34aee`, `2693e941`, `074b2cc4`, `ffd783da`, `931b1d9d`).
- [x] Lot 2 : `OPUS-026` (`6d0deb25`), `OPUS-104` (`a4e8616a`), `OPUS-103` (`72f7bb83`).
- [x] Lot 4 : `OPUS-190` (`7147d208`), `OPUS-189` (`6d35e6b5` + durcissement contournement 2 étapes `05785180`), `OPUS-184` (`6e9c241e`), `OPUS-185` (`fb9ed1cc`), `OPUS-186` (`6e171692`), `OPUS-187` (`9c119742`), `OPUS-188` (`381fcc94`).
- [x] Lot 3 : `OPUS-191` (`4e70bdd6`), `OPUS-023` (`db6ab6b6`), `OPUS-025` (`b4c2be60`), `OPUS-024` (`168dfc1f`), `OPUS-027` côté Unleash U-1..U-4 + `VCS_REF -> UNLEASH_GIT_REVISION` (`e9cffbfe` ; U-5 pont ActionBroker→C12 consigné comme arbitrage dédié).
- [x] Portes complètes locales (`cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`, `cargo deny --all-features check`, `cargo test --workspace --all-features --locked` + `--doc` + `--ignored` fixtures = `2 804` tests PASS, `0` FAIL, GUI `format:check`/`typecheck`/`lint`/`vitest` `75/75` `589/589`/`vite build`/`ts-rs` `0` diff, Python `unittest` `93/93`, `generate_sbom.py --check-spdx --check` `1322/1322`, `kubectl kustomize` `dev`/`qa`/`prod-ha`, `current_state.py --check`, `validate.py` `0 errors`, `0` diff `.github/workflows/`) + vérification indépendante (subagent lecture seule).
- [x] CI NAS (`ci` `#49481338938` 5/5 sur PR #7, `ci` `#49489606084` 5/5 sur `dev@d3760d1f`, `container-image` `#49499593672` 6/6 + Docker Scout `0C/0H/0M/0L` + SBOM/SLSA `mode=max` sur `dev@642a153e`), fusion `dev`, qualification live K8s **DEV** (`10/10 + 10b PASS`) et **QA** (`11/11 + 10b PASS`, parité digest DEV == QA `sha256:9bc2b9db…`), promotion `dev → main` (`--ff-only`, 0 tag `v*`) et nettoyage Git post-merge (branche distante, branche locale, `git worktree prune`, `git fetch --prune`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Prévol K8s OPUS-191 L1 (`provider list=[]` DEV/QA), worktree unique `.claude/worktrees/m63-opus55-remediation`, fiche goal + `HANDOFF.md` | `.claude/state/goals/g0040-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Worktree propre `dd7e6296`, L1 DEV/QA 0 violation | done |
| T1 | Lot 1 — Rejeu RED → GREEN des 5 correctifs Vague 1 (`OPUS-001`, `002`, `102`, `106`, `105`) | `crates/unleash-{daemon,cli,web,store}/`, `docs/`, `deploy/` | T0 | `implementer` | `frontier` | 5/5 RED vérifiés sur `dd7e6296` → GREEN (`44e34aee`..`931b1d9d`) | done |
| T2 | Lot 2 — Clôture M46 & rejet Vague 1 (`OPUS-026`, `OPUS-104`, `OPUS-103`) | `crates/unleash-{store,daemon,web}/`, `docs/`, `.claude/specs/` | T1 | `implementer` | `frontier` | `persist_sync` 6/6, `t_aud_unl_003_persist_sync` 5/5, `security_hardening` 11/11 (`6d0deb25`, `a4e8616a`, `72f7bb83`) | done |
| T3 | Lot 4a + Lot 3 (`OPUS-190` → `OPUS-191` → `OPUS-189`) : SSRF, `PlacementClass`, secrets write-only | `crates/unleash-{protocol,model-router,store,daemon}/`, `docs/`, `.claude/architecture/adr/` | T2 | `implementer` | `frontier` | `7147d208`, `4e70bdd6`, `6d35e6b5`, `05785180` (`t_f012_profile_service_ipc` + 2-step hop RED → GREEN) | done |
| T4 | Lot 4b (`OPUS-184..187`) : Confinement Seccomp, bwrap, Seatbelt macOS, `$HOME` | `crates/unleash-{platform,process-host}/` | T3 | `implementer` | `frontier` | `6e9c241e`, `fb9ed1cc`, `6e171692`, `9c119742` (`unleash-platform` + `unleash-process-host` 100 % PASS) | done |
| T5 | Lot 3 + Lot 4c (`OPUS-023`, `OPUS-025`, `OPUS-188`, `OPUS-024`, `OPUS-027`) : `prod-ha`, OIDC stateless + `__Host-`, launch token loopback `none`, `unleash worker mission` | `deploy/k8s/`, `crates/unleash-{web,cli}/`, `apps/gui-renderer/`, `tools/`, `examples/`, `docs/`, `.claude/` | T4 | `implementer` | `frontier` | `db6ab6b6`, `b4c2be60`, `381fcc94`, `168dfc1f`, `e9cffbfe` (Rust + Vitest + Python + Kustomize 100 % PASS) | done |
| T6 | Portes complètes locales, revue indépendante (subagent lecture seule), fusion PR #7 (`d3760d1f`), CI NAS + `container-image` (`0C/0H` Scout), qualification live K8s DEV (`10/10`) & QA (`11/11`), pins K8s, nettoyage Git post-merge & promotion `dev → main` (0 tag `v*`) | `HANDOFF.md`, `deploy/k8s/overlays/*/kustomization.yaml`, `.claude/`, `CHECKSUMS.sha256` | T5 | `verifier` | `frontier` | CI `49481338938`/`49489606084` 5/5 + `container-image` `49499593672` 6/6 (`0C/0H/0M/0L`), DEV `10/10+10b PASS`, QA `11/11+10b PASS`, branches supprimées, worktree pruné | done |
