# g0045-m83-v1-final — Mandat Actif 83 : Clôture Finale & Tampon V1 (`PREC-003/013/014`, `OPUS-031` U1/U2, `ASTRA-030` P1 & Promotion `dev → main`)

- Statut : in_progress
- Demandé : 2026-12-16T18:10:00+01:00 par l'utilisateur ; outil : Antigravity (`/goal /swarm /boost`)
- Branche : `feat/m83-prec-opus031-v1-stamp` (PR #14 → `dev`) ; base : `dev@0ba46de80d77409f1f0d60a98d0a304a46888472`
- Worktree unique : `.claude/worktrees/g0045-m83-prec` (worktree temporaire `.claude/worktrees/g0045-m83-opus031` & branche `feat/m83-opus031` déjà nettoyés après cherry-pick)
- Sources canoniques (lecture seule stricte) :
  - Audit « Précision » M77 (`precision-20261216`) : `series/unleash/{PREC-003,PREC-013,PREC-014}.patch` (`.patch` uniquement, zéro merge `wt-unleash`, `prevol.py unleash origin/dev` → `decision=precision`, `BARB-008` déjà identique sur `dev`)
  - Audit Opus 5.5 : `lots/lot7b/plans/OPUS-031.md` §3 (`U1` + `U2`) + 5 `ABSENT_REJEU` (`OPUS-001`, `002`, `102`, `105`, `106`)
  - Audit Astra 6.3 M69 : `ASTRA-030` (P1) + Groupes 4/10/11 + `ASTRA-075` + `ASTRA-120`
- Options : Swarm multi-workers (`prec-closer`, `opus031-builder`, `m83-verifier` 2e paire d'yeux indépendante), zéro dépendance Cargo ajoutée, CI NAS `5/5`, mono-build OCI `ASTRA-120` (`0C/0H` Docker Scout) déployé à digest identique `DEV == QA`, promotion `--ff-only` `dev → main` (**0 tag `v1.0.0`** sans accord explicite de Louis), nettoyage Git/worktree systématique post-merge.

## Critères de terminé (Mandat 83 §1–§3)

- [x] **Audit « Précision » (`PREC-003` P1, `PREC-013` P2, `PREC-014` P1)** : `SHA256SUMS` vérifiés, appliqués RED → GREEN (`b8c2ec9b`, `00e285ad`, `a12d326d`), `EXACT MATCH` contre-vérifié par `m83-verifier`, `BARB-008` confirmé intact.
- [x] **Couture `OPUS-031` Phase 2 (`U1` + `U2`)** : `U1` (`76725008`, `EgressProxy::start_with_upstream` chaînant `CONNECT`/HTTP vers proxy amont imposé, `0` `TcpStream::connect` direct, `5/5` tests egress PASS `spy_hits=0`) + `U2` (`11f66c44`, `web_research` `--web-fetch-url` fail-closed avant toute I/O si `AIGUARD_WORKER_EGRESS_MODE != c12-and-web-permits` ou `HTTPS_PROXY` absent, artefact `egress_denied` sur `403`/`407`, `0` nouvelle dépendance Cargo, `wire.rs` & `docs/ai-guard-integration.md` synchronisés, `4/4` `opus_031_web_research` PASS).
- [x] **Ré-audit `ASTRA-030` (P1) & 5 `ABSENT_REJEU` Opus** : `ASTRA-030` 100 % conforme côté Unleash (`69/69` `unleash-aifm-bootstrap --lib` + `17/17` `worker_missions_v2` PASS ; route `/batch-report/read` encore absente côté `ovpt-aifm`, Unleash reste fail-closed `PendingReconciliation`) ; 5 `ABSENT_REJEU` (`7/7` tests ciblés PASS).
- [x] **Portes locales & Revue Indépendante (`m83-verifier` `SIGN-OFF PASS`)** : `fmt`, `clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked`, `cargo doc --workspace --no-deps --locked`, `cargo deny check` (100 % PASS) ; exercice réel SQLite sauvegarde → mutation → validation → restauration à froid (`read_only_recovery` + nouvelle `authority_generation` + `0` perte) ; `verify_demo_campaign.py --expected-count 53` `[PASS]` + inspection visuelle `thumbnail.png` (`18`, `20`, `48`) ; `verify-k8s-interconnect.py --require-worker-v2` DEV `14/14` & QA `14/14` PASS.
- [ ] **CI NAS, Mono-Build OCI `ASTRA-120` & Qualification Live `DEV == QA`** : PR #14 `ci` `5/5` → merge `dev` → nettoyage worktree/branche → `container-image` `6/6` (`0C/0H` fixable) → miroir Harbor DEV + pins K8s + déploiement & recettes live `DEV == QA` (`verify_k8s_unleash.py`, `PREC-013/014`, `OPUS-031 U2`, Interconnect `14/14`, HA `GAP=0`, Logs `ns=unleash` `100 %` JSON) → clôture docs + `dev` CI `5/5` → promotion `--ff-only` `dev → main` (**0 tag `v1.0.0`**).
