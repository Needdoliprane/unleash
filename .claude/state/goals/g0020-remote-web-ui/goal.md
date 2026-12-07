# g0020-remote-web-ui — Interface Web distante opt-in (`unleash-web`, ADR-27)

- Statut : done
- Demandé : 2026-12-07T00:10:05Z par l'utilisateur ; outil : Antigravity
- Branche : goal/g0020-remote-web-ui ; base : dev@59e02a36 ; code qualifié : `3b304f4d`
- Options : merge=oui, dry-run=non

## Objectif reformulé
Implémenter intégralement l'interface Web distante opt-in `unleash-web` (`ADR-27`, `.claude/specs/remote-web-ui.md`) sans aucun impact sur le cœur autonome (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui`) :
1. Extraire le cœur de présentation agnostique de Tauri (`crates/unleash-gui-core`) et la reprise de curseur `EventSynchronizer` sans régression Tauri ni dérive `ts-rs`.
2. Livrer `crates/unleash-web` + `unleash web serve` servant `apps/gui-renderer/dist`, les 200 opérations `PAR-*` (excluant `Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment`), le parseur Markdown `pulldown-cmark` et le flux temps réel SSE `/api/v1/events` avec heartbeat, `EventCursor`, `ResyncRequired` et plafonds par session/global.
3. Implémenter les 5 profils d'authentification (`local -> none`, `none` distant opt-in, `one_time_code`, `password` Argon2id, `oidc` Keycloak PKCE S256) + `trusted_proxy` + durcissement complet (HTTPS distant obligatoire, Host/Origin/Sec-Fetch-Site/CSRF, CSP stricte, rate-limiting, audit acteur, secrets write-only désactivés par défaut).
4. Livrer `apps/gui-renderer/src/ipc/webBridge.ts`, la sélection automatique hors Tauri, l'écran d'authentification OVPT 2026 (WCAG 2.2 AA), le bandeau d'avertissement `none` distant, l'indicateur d'acteur + déconnexion et les notices de limites distantes.
5. Livrer les modèles opérationnels vérifiés (`deploy/web/` : Nginx, HAProxy, AI-Guard ingress aligné sur `/Volumes/personal_folder/ai-guard@ef82b3cd`, exemple TOML) et la suite complète de tests parité + sécurité négative + OIDC + SSE + Vitest + revues indépendantes + gates Docker/macOS/CI.

## Rattachement
Jalon : Post-M7 opt-in (`ADR-27`) — Features : F014, F015, F017 — Exigences : REQ-UI-012, REQ-UI-013, REQ-UI-014, REQ-SEC-001, REQ-SEC-002, REQ-SEC-003, REQ-CORE-010 — Invariants : INV-003, INV-032, INV-046, INV-052, INV-054, INV-056, INV-057.

## Critères de terminé
- [x] `cargo fmt --all -- --check` → exit 0 (Docker Linux + macOS)
- [x] `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → exit 0 (Docker Linux `40.40s`, 0 warning)
- [x] `cargo test --workspace --all-features --locked` (incluant parité 200 ops, 4 refusées, sécurité négative, OIDC PKCE/JWKS EdDSA/ES256/RS256, SSE multi-onglets & `ResyncRequired`) → **2 309 passed, 0 failed** (Docker Linux) + **54 passed, 0 failed** (`fixture-test --ignored`)
- [x] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` → exit 0 (0 warning)
- [x] `cargo deny check` → exit 0 (`advisories ok, bans ok, licenses ok, sources ok` ; `argon2 0.5.3` MIT/Apache-2.0 justifiée)
- [x] `python3 -B qualification/probes/check_standalone_dependencies.py` → OK (`3/3` : `unleash-web` et `unleash-aifm-bootstrap` absents d'`unleash-daemon`, `unleash-client`, `unleash-tui`, `unleash-gui` ; `unleash-gui-core` et `unleash-web` sans Tauri ni stockage)
- [x] `pnpm run format:check && pnpm run typecheck && pnpm run lint && pnpm run test && pnpm run build` dans `apps/gui-renderer` → exit 0 (**62/62 fichiers, 503/503 tests**, build `1.68s`), zéro dérive `ts-rs`
- [x] `python3 -B tools/generate_sbom.py --check && python3 -B tools/design-package/validate.py . && python3 -B tools/design-package/current_state.py . --check` → `0 errors` (`1 141` composants SBOM)
- [x] Revues indépendantes `verifier` : **Verifier B APPROUVÉ** (`b3bb9fd2`, Lots 4, 5, spec & `unleash-platform`) et **Verifier A APPROUVÉ** (`f119a7c4`, Lots 1, 2, 3, sécurité/crypto/wire)
- [x] Fusion `dev`, push `origin/dev` et vérification CI GitHub Actions (étape d'intégration finale)

## Hors périmètre et gates externes transparents
- Aucune modification de `main`, aucun tag ni release (`AGENTS.md` §9).
- Aucune modification d'invariant `INV-*` ; aucune écoute TCP ajoutée dans `unleashd`.
- **Gate externe `EXT-OIDC`** : recette contre un serveur Keycloak externe réel (`not_run` ; couverture complète exécutée sur serveur OIDC/JWKS HTTPS réel local avec vraie cryptographie `ring` `RS256`/`ES256`/`EdDSA`, PKCE S256 et 19 cas négatifs).
- **Syntaxe native Nginx/HAProxy (`nginx -t` / `haproxy -c`)** : binaires absents sur le poste hôte (`not_run` ; validation syntaxique/sécurité manuelle + revue indépendante Verifier 1 & Verifier B + validation stricte YAML/TOML passées).
- **Dépôt partenaire `/Volumes/personal_folder/ai-guard@ef82b3cd`** : aucune écriture ; mandat d'évolution produit hors dépôt (`MANDAT-AI-GUARD-ADR27-WEB-INGRESS.md`) à remettre à Louis.

## Plan
| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| t01 | Lot 1 — Extraction `crates/unleash-gui-core`, reprise curseur `unleash-client`, refactor `unleash-gui` + garde standalone | `crates/unleash-gui-core/`, `crates/unleash-gui/`, `crates/unleash-client/src/events.rs`, `Cargo.toml`, `qualification/probes/check_standalone_dependencies.py` | — | systems-implementer | strong / inherit | `cargo test` (`45/45`) + `TS_RS_DRIFT=0` + Verifier A | done |
| t02 | Lot 4 — `webBridge.ts`, sélection auto `App.tsx`, `RemoteAuthGate.tsx`, bandeau `none` distant, acteur/déconnexion `TopBar`, tests Vitest | `apps/gui-renderer/src/ipc/webBridge.ts`, `apps/gui-renderer/src/ipc/tauriBridge.ts`, `apps/gui-renderer/src/components/RemoteAuthGate.tsx`, `apps/gui-renderer/src/components/remoteAuth.css`, `apps/gui-renderer/src/components/TopBar.tsx`, `apps/gui-renderer/src/App.tsx`, `apps/gui-renderer/src/__tests__/webBridge.test.tsx` | — (contrat HTTP/SSE figé) | ui-implementer | standard / inherit | `62/62` fichiers, `503/503` tests + Verifier B | done |
| t03 | Lot 5 — Modèles opérationnels `deploy/web/` (Nginx, HAProxy, AI-Guard ingress aligné `ai-guard@ef82b3cd`, TOML, README) | `deploy/web/` | — | implementer | standard / inherit | TOML/YAML strict + test Linux `S_ISGID` + Verifier B | done |
| t04 | Lots 2 & 3 — `crates/unleash-web` complet (assets, 200 ops, Markdown, SSE, 5 modes auth + `trusted_proxy`, OIDC PKCE/JWKS, Argon2id, CSRF/Origin/Host/CSP/rate-limit/audit/secrets write-only) + `unleash web serve` + suite de tests complète | `crates/unleash-web/`, `crates/unleash-cli/`, `Cargo.toml`, `Cargo.lock` | t01 | systems-implementer | strong / inherit | `unleash-web` (`31/31`) + `unleash-cli` (`75/75`) + `cargo deny` + Verifier A | done |
| t05 | Revues indépendantes Verifier A & B + remédiations + gates Docker Linux (`2 309` + `54` fixtures) + macOS + smoke live + SBOM + fusion `dev` | `.claude/state/goals/g0020-remote-web-ui/`, `qualification/packaging/`, `crates/unleash-platform/src/rendezvous.rs` | t01, t02, t03, t04 | verifier + integrator | strong / inherit | Verifier A & B APPROUVÉ + 6/6 gates Docker + SBOM/validate OK | done |

## Résultat
- **Commits qualifiés (`goal/g0020-remote-web-ui` → `3b304f4d`)** :
  - `00d7dd25` : correctif déterministe `t_f007_007` (course concurrente `BindRole` vue sur CI Ubuntu).
  - `580b2f3f` / `b6f90355` : Lot 1 `crates/unleash-gui-core`, `EventSynchronizer::resume_from_cursor`, refactor `unleash-gui` sans dérive `ts-rs`, garde `check_standalone_dependencies.py`.
  - `54a530b8` / `849bd831` : Lot 4 `webBridge.ts`, `RemoteAuthGate.tsx`, bandeau `none` distant, `TopBar`, tests Vitest.
  - `0548977d` / `0671f95d` : Lot 5 `deploy/web/` (Nginx, HAProxy, AI-Guard ingress, TOML, README).
  - `38bee3f6`, `46d028ae`, `b3bb9fd2` : remédiations Verifier 1 & Verifier B (`B-1`/`B-1-bis` dont `fchmod(0o700)` anti-`S_ISGID` dans `unleash-platform/src/rendezvous.rs` + `initContainer`, `M-1`..`M-4`, `M-3-bis`/`M-3-ter`, Mineurs #1..#8, `m-1`) → **Verifier B APPROUVÉ**.
  - `b20614da` / `9b96a97b` : Lots 2 & 3 `crates/unleash-web` + CLI `unleash web serve` + `argon2 0.5.3` (`cargo deny check` OK).
  - `e8ce1ce1` : SBOM CycloneDX (`1 141` composants) + `THIRD-PARTY-LICENSES`.
  - `f119a7c4`, `92ed42f8`, `3b304f4d` : remédiation intégrale des 16 constats Verifier A (`B-1`..`B-3`, `M-1`..`M-8`, `m-1`..`m-5`), correctif `RawMode` Linux clippy et tests `413` TCP-RST-free → **Verifier A APPROUVÉ**.
- **Preuves exécutées** :
  - Banc Docker Linux partagé (`unleash-bench-m4b-20261125`, `/cargo-target/shared`) : `fmt` PASS, `clippy --workspace -D warnings` PASS (`40.40s`), `cargo test --workspace --all-features` **2 309 passed / 0 failed**, `cargo doc -D warnings` PASS, `fixture-test --ignored` **54 passed / 0 failed**.
  - Frontend (`apps/gui-renderer`, cache SSD unique) : `format:check` PASS, `typecheck` PASS, `lint` PASS (`0` warning), Vitest **62/62 fichiers / 503/503 tests**, `vite build` PASS (`1.68s`), `TS_RS_DRIFT=0`.
  - Hôte macOS : `cargo deny check` PASS, `check_standalone_dependencies.py` **3/3 OK**, `generate_sbom.py --check` OK, `unittest discover -s tools` **37 tests OK**, smoke bout-en-bout réel `unleashd` + `unleash web serve` (`dist` réel, CSP stricte, `/api/v1/auth/status`, `GetDaemonStatus`, survie `INV-032`) **4/4 OK**.
