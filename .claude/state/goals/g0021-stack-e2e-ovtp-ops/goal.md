# g0021-stack-e2e-ovtp-ops — Montage de la stack complète Unleash & tests E2E sur Keycloak mutualisé `ovtp-ops`

- Statut : done
- Demandé : 2026-12-07T21:02:12+01:00 par l'utilisateur (Mandat Agent Neon Unleash + Mandat générique migration Keycloak `ovtp-ops`) ; outil : Antigravity
- Terminé : 2026-12-07T22:02:00+01:00
- Branche : `goal/g0021-stack-e2e-ovtp-ops` → intégrée sur `dev` ; base : `dev@ea71f553`
- Options : merge=oui, dry-run=non

## Objectif reformulé

1. **Règle globale permanente Handoff & Traçabilité** : ancrer `.claude/rules/handoff-traceability.md` dans `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, maintenir `HANDOFF.md` à la racine et le refléter dans `.claude/state/current-state.md`.
2. **Prévol & build complet reproductible** : compiler tous les binaires Rust (`unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker`, `unleash-gui`) et le bundle `apps/gui-renderer/dist`, établir la baseline unitaire/intégration/frontend et sécuriser les dépendances (`cargo deny`).
3. **Montage complet & migration vers `ovtp-ops`** : livrer et démarrer la stack locale reproductible `unleashd` (socket Unix `0600`, zéro TCP, `INV-032`) + `unleash-web` derrière Nginx TLS (`https://unleash.ovpt.localhost:17432`) raccordée au realm `unleash` du Keycloak 26.8.2 mutualisé `/Volumes/personal_folder/ovtp-ops` (`https://sso.ovpt.test:18440/realms/unleash`, réseau Docker `ovtp-identity`, CA `ovtp_ops_public_ca:ro`).
4. **Campagne E2E complète (nominal + adversarial, `UNLEASH_LIVE_TESTS=0`)** : `E2E-01`..`E2E-09` (OIDC PKCE S256, RBAC négatif `unleash-viewer`, cross-realm `aifm`, CA invalide fail-closed, durcissement HTTP, `CreateProject`/SSE/quota 429, logout réel Keycloak, zéro fuite logs) + `E2E-10`..`E2E-13` (CLI UDS `0600`, `unleash dev seed`, Workflow v1.1 draft/validate/publish + projections + SSE `Last-Event-ID`, isolation JWKS multi-realm, modes `none` distant fail-closed / `one_time_code` / `password` Argon2id).
5. **Correctifs ciblés + vérification complète** : corriger les défauts découverts avec tests de non-régression, exécuter les gates complets workspace Linux + macOS + `ovtp-ops/scripts/verify.py`, intégrer sur `dev`, livrer `HANDOFF.md` complet et vérifier la CI.

## Rattachement

Jalon : Post-M7 E2E & intégration `ovtp-ops` (`ADR-25`, `ADR-27`) — Features : F001, F003, F005, F011, F012, F014, F015, F017, F019 — Invariants : INV-003, INV-032, INV-046, INV-052, INV-054, INV-056, INV-057.

## Résultat

Objectif atteint et prouvé (`2026-12-07T22:02:00+01:00`) :

- **Gouvernance permanente** : `.claude/rules/handoff-traceability.md`, `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` et [`HANDOFF.md`](../../../../HANDOFF.md) ancrés et validés.
- **Sécurité dépendances (`814150f1`)** : `serde_json` `1.0.154` → `1.0.157` (`RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`), `cargo deny check` → PASS, SBOM à jour (`generate_sbom.py --check` → PASS).
- **2 défauts réels corrigés avec non-régression (`23e488da`)** :
  1. `crates/unleash-platform/src/peer_cred.rs` : `SO_PEERCRED` Linux accepte désormais `ucred.pid == 0` à travers des PID namespaces de conteneurs distincts (`pid: None`) tout en vérifiant strictement `uid`/`gid` authentifiés par le noyau (débloque les déploiements sidecar Docker/K8s `unleash-web` ↔ `unleashd`).
  2. `crates/unleash-web/src/server.rs` : `post_logout_redirect_uri` inclut le `/` final canonique aligné avec Keycloak 26.8.2 (`ovtp-ops`).
- **Stack reproductible `ovtp-ops` (`e214ac43`)** : `deploy/web/{unleash-web.ovtp-ops.example.toml,nginx-ovtp-ops.conf,compose.ovtp-ops.yaml,README.md}` + `tools/e2e/{stage_ovtp_ops_stack.py,run_ovtp_ops_e2e.py,run_business_and_modes_e2e.py}`. Stack active et saine (`unleashd` `network_mode=none` + `unleash-web` + `unleash-proxy` sur `127.0.0.1:17432`), zéro écriture dans `/Volumes/personal_folder/ovtp-ops`.
- **Preuves complètes** : `ovtp-ops/scripts/verify.py` (**10/10 PASS**), `E2E-01`..`E2E-09` (**9/9 PASS**), `E2E-10`..`E2E-13` (**4/4 PASS**), workspace Linux (`fmt`, `clippy -D warnings`, **314 suites / 2 311 passed / 0 failed / 103 ignored**, `RUSTDOCFLAGS="-D warnings" cargo doc` 25 crates), frontend (`format:check`, `typecheck`, `lint`, `test`, `build`), Python `unittest` (37 tests OK). Voir [`HANDOFF.md`](../../../../HANDOFF.md) et le [journal](journal.md).
