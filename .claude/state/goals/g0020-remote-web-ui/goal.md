# g0020-remote-web-ui — Interface Web distante opt-in (`unleash-web`, ADR-27)

- Statut : in_progress
- Demandé : 2026-12-07T00:10:05Z par l'utilisateur ; outil : Antigravity
- Branche : goal/g0020-remote-web-ui ; base : dev@59e02a36
- Options : merge=oui, dry-run=non

## Objectif reformulé
Implémenter intégralement l'interface Web distante opt-in `unleash-web` (`ADR-27`, `.claude/specs/remote-web-ui.md`) sans aucun impact sur le cœur autonome (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui`) :
1. Extraire le cœur de présentation agnostique de Tauri (`crates/unleash-gui-core`) et la reprise de curseur `EventSynchronizer` sans régression Tauri ni dérive `ts-rs`.
2. Livrer `crates/unleash-web` + `unleash web serve` servant `apps/gui-renderer/dist`, les 200 opérations `PAR-*` (excluant `Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment`), le parseur Markdown `pulldown-cmark` et le flux temps réel SSE `/api/v1/events` avec heartbeat, `EventCursor`, `ResyncRequired` et plafonds par session/global.
3. Implémenter les 5 profils d'authentification (`local -> none`, `none` distant opt-in, `one_time_code`, `password` Argon2id, `oidc` Keycloak PKCE S256) + `trusted_proxy` + durcissement complet (HTTPS distant obligatoire, Host/Origin/Sec-Fetch-Site/CSRF, CSP stricte, rate-limiting, audit acteur, secrets write-only désactivés par défaut).
4. Livrer `apps/gui-renderer/src/ipc/webBridge.ts`, la sélection automatique hors Tauri, l'écran d'authentification OVPT 2026 (WCAG 2.2 AA), le bandeau d'avertissement `none` distant, l'indicateur d'acteur + déconnexion et les notices de limites distantes.
5. Livrer les modèles opérationnels vérifiés (`deploy/web/` : Nginx, HAProxy, AI-Guard ingress aligné sur `/Volumes/personal_folder/ai-guard`, exemple TOML) et la suite complète de tests parité + sécurité négative + OIDC + SSE + Vitest + revue indépendante + gates Docker/macOS/CI.

## Rattachement
Jalon : Post-M7 opt-in (`ADR-27`) — Features : F014, F015, F017 — Exigences : REQ-UI-012, REQ-UI-013, REQ-UI-014, REQ-SEC-001, REQ-SEC-002, REQ-SEC-003, REQ-CORE-010 — Invariants : INV-003, INV-032, INV-046, INV-052, INV-054, INV-056, INV-057.

## Critères de terminé
- [ ] `cargo fmt --all -- --check` → exit 0
- [ ] `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → exit 0
- [ ] `cargo test --workspace --all-features --locked` (incluant parité 200 ops, 4 refusées, sécurité négative, OIDC PKCE/JWKS, SSE multi-onglets & `ResyncRequired`) → 0 failed
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` → exit 0
- [ ] `cargo deny check` → exit 0 (dépendance `argon2` justifiée et conforme Apache-2.0)
- [ ] `python3 -B qualification/probes/check_standalone_dependencies.py` → OK (`unleash-web` et `unleash-aifm-bootstrap` absents d'`unleash-daemon`, `unleash-client`, `unleash-tui`, `unleash-gui`)
- [ ] `pnpm run format:check && pnpm run typecheck && pnpm run lint && pnpm run test && pnpm run build` dans `apps/gui-renderer` → exit 0, zéro dérive `ts-rs`
- [ ] `python3 -B tools/generate_sbom.py --check && python3 -B tools/design-package/validate.py .` → `0 errors`
- [ ] Revues indépendantes `verifier` (Rust/sécurité + UI/accessibilité) → acceptées
- [ ] Fusion `dev`, push `origin/dev` et CI GitHub Actions verte

## Hors périmètre
- Aucune modification de `main`, aucun tag ni release (`AGENTS.md` §9).
- Aucune modification d'invariant `INV-*`.
- Aucune écoute TCP ajoutée dans `unleashd`.
- Recette contre un serveur Keycloak externe réel (gate externe `EXT-OIDC` documentée ; tests complets sur serveur OIDC/JWKS HTTPS réel local avec vraie crypto RSA/ECDSA/EdDSA).

## Plan
| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| t01 | Lot 1 — Extraction `crates/unleash-gui-core`, reprise curseur `unleash-client`, refactor `unleash-gui` + garde standalone | `crates/unleash-gui-core/`, `crates/unleash-gui/`, `crates/unleash-client/src/events.rs`, `Cargo.toml`, `qualification/probes/check_standalone_dependencies.py` | — | systems-implementer | strong / inherit | `cargo test -p unleash-gui-core -p unleash-gui -p unleash-client` + `TS_RS_DRIFT=0` | in_progress |
| t02 | Lot 4 — `webBridge.ts`, sélection auto `App.tsx`, `RemoteAuthGate.tsx`, bandeau `none` distant, acteur/déconnexion `TopBar`, tests Vitest | `apps/gui-renderer/src/ipc/webBridge.ts`, `apps/gui-renderer/src/ipc/tauriBridge.ts`, `apps/gui-renderer/src/components/RemoteAuthGate.tsx`, `apps/gui-renderer/src/components/remoteAuth.css`, `apps/gui-renderer/src/components/TopBar.tsx`, `apps/gui-renderer/src/App.tsx`, `apps/gui-renderer/src/__tests__/webBridge.test.tsx` | — (contrat HTTP/SSE figé) | ui-implementer | standard / inherit | `pnpm run format:check && typecheck && lint && test && build` | in_progress |
| t03 | Lot 5 — Modèles opérationnels `deploy/web/` (Nginx, HAProxy, AI-Guard ingress aligné `ai-guard`, TOML, README) | `deploy/web/` | — | implementer | standard / inherit | validation syntaxique & revue sécurité | in_progress |
| t04 | Lots 2 & 3 — `crates/unleash-web` complet (assets, 200 ops, Markdown, SSE, 5 modes auth + `trusted_proxy`, OIDC PKCE/JWKS, Argon2id, CSRF/Origin/Host/CSP/rate-limit/audit/secrets write-only) + `unleash web serve` + suite de tests complète | `crates/unleash-web/`, `crates/unleash-cli/`, `Cargo.toml`, `Cargo.lock` | t01 | systems-implementer | strong / inherit | `cargo test -p unleash-web -p unleash-cli` + `cargo deny check` | pending |
| t05 | Revue indépendante sécurité/Rust + UI/a11y + gates complètes Docker Linux + macOS + SBOM + fusion `dev` | `.claude/state/goals/g0020-remote-web-ui/`, `qualification/packaging/` | t01, t02, t03, t04 | verifier + integrator | strong / inherit | gates complètes + CI `dev` verte | pending |

### Actions de clôture ouvertes

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| t01 | `crates/unleash-gui-core` + `unleash-gui` + `unleash-client` verts sans dérive `ts-rs` | Implémentation en cours dans `.claude/worktrees/g0020-lot1-gui-core` (`systems-implementer`) |
| t02 | `webBridge.ts` + `RemoteAuthGate.tsx` + `App.tsx` verts sous Vitest/ESLint/tsc/build | Implémentation en cours dans `.claude/worktrees/g0020-lot4-web-ui` (`ui-implementer`) |
| t03 | Modèles Nginx, HAProxy, AI-Guard ingress et TOML livrés sous `deploy/web/` | Implémentation en cours dans `.claude/worktrees/g0020-lot5-deploy` (`implementer`) |
| t04 | `crates/unleash-web` + `unleash web serve` + 5 modes auth + tests sécurité/OIDC/SSE verts | Attend intégration t01 dans `goal/g0020-remote-web-ui` (`systems-implementer`) |
| t05 | Revues indépendantes, gates Docker/macOS/deny/SBOM/validate, push `origin/dev` et CI verte | Attend t01..t04 (`verifier` + ROOT) |

## Résultat
En cours d'exécution.
