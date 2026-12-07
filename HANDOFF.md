# HANDOFF — `/Volumes/personal_folder/Unleash`

Document vivant maintenu selon la règle globale permanente [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) (et reflété dans [`.claude/state/current-state.md`](.claude/state/current-state.md)).

## 1. Identité d'exécution

- **Date / heure (dernière mise à jour)** : `2026-12-07T21:09:30+01:00`
- **Projet** : `OVPT Unleash` (`/Volumes/personal_folder/Unleash`)
- **Branche active** : `goal/g0021-stack-e2e-ovtp-ops` (worktree `.claude/worktrees/g0021-stack-e2e-ovtp-ops`)
- **SHA Git de départ** : `ea71f5531bbbba56dbd8bbb09aad6e123d1c8625` (`dev@ea71f553`)
- **SHA Git courant / final** : en cours de constitution (initialisation gouvernance `g0021`)
- **État `git status`** : initialisation de `.claude/rules/handoff-traceability.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `HANDOFF.md`, `.claude/state/goals/g0021-stack-e2e-ovtp-ops/`

## 2. Journal chronologique des actions

1. **`2026-12-07T21:03:13+01:00` — Prévol `ovtp-ops` et poste hôte** :
   - Vérification lecture seule du Keycloak mutualisé `/Volumes/personal_folder/ovtp-ops` (`verify.py` → **10/10 PASS**).
   - Lecture de `.state/public/manifest.json` et des métadonnées non secrètes de `.state/clients/unleash/handoff.json` (realm `unleash`, issuer `https://sso.ovpt.test:18440/realms/unleash`, client `unleash-web` PKCE S256, origine `https://unleash.ovpt.localhost:17432`, rôles `unleash-operator`, utilisateurs `unleash-operator` et `unleash-viewer`).
   - Constat outillage hôte : `rustc`, `cargo`, `pnpm`, `node`, `python3`, `openssl`, `curl`, `ollama` présents ; `nginx`, `haproxy`, `chromedriver` absents sur l'hôte (`nginx:stable-alpine` présent dans Docker ; `unleash.ovpt.localhost` résout nativement `127.0.0.1` / `::1` ; `sso.ovpt.test` absent de `/etc/hosts` hôte mais résolu nativement sur le réseau Docker `ovtp-identity`).
   - Constat code anticipé : `crates/unleash-web/src/server.rs:1273` transmet `post_logout_redirect_uri` sans slash final alors que `deploy/web/README.md:112` et `ovtp-ops/scripts/provision.py:389` enregistrent `https://unleash.ovpt.localhost:17432/` (à qualifier en réel contre `ovtp-ops` et corriger si refusé).
2. **`2026-12-07T21:08:40+01:00` — Création du worktree dédié** :
   - `.claude/worktrees/g0021-stack-e2e-ovtp-ops` créé depuis `dev@ea71f553` conformément à `.claude/rules/worktrees.md`.
3. **`2026-12-07T21:09:30+01:00` — Ancrage de la règle globale Handoff & Traçabilité** :
   - Création de `.claude/rules/handoff-traceability.md`.
   - Référencement dans `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`.
   - Initialisation de `HANDOFF.md` et `.claude/state/goals/g0021-stack-e2e-ovtp-ops/{goal.md,journal.md}`.

## 3. Preuves vérifiées

- `python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py` → **PASS (10/10)** (`2026-12-07T21:03:13+01:00`).
- *(Suite des preuves build, baseline, stack locale et E2E à enregistrer au fil de l'exécution.)*

## 4. État des tâches

- **Terminées et prouvées** :
  - Prévol `ovtp-ops` (`verify.py` 10/10 PASS) et vérification contrat realm `unleash`.
  - Création du worktree `goal/g0021-stack-e2e-ovtp-ops`.
- **En cours** :
  - Validation dossier `.claude/` après ajout de `.claude/rules/handoff-traceability.md` et `HANDOFF.md` (`current_state.py`, `regen.py`, `validate.py`).
- **Restantes / Bloquées** :
  - Build complet binaires Rust + bundle `apps/gui-renderer/dist` + baseline tests.
  - Montage stack locale reproductible `deploy/web/compose.ovtp-ops.yaml` (`unleashd` + `unleash-web` + Nginx TLS sur `ovtp-identity` + `ovtp_ops_public_ca:ro`).
  - Campagne E2E complète (OIDC `unleash-operator` / `unleash-viewer` / cross-realm / CA invalide / CSRF / SSE / logout / Argon2id / OTP / `none` distant / Workflow `v1.2` + ledger / `ActionBroker`+`GuardPort` fail-closed / `F019` + SSE temps réel).
  - Correctifs ciblés (dont vérification `post_logout_redirect_uri` sur `ovtp-ops`), gates complets, intégration `dev`, push `origin/dev` et CI.

## 5. Ressources actives

- **Worktrees Unleash** :
  - `/Volumes/personal_folder/Unleash` (`dev@ea71f553`, principal)
  - `/Volumes/personal_folder/Unleash/.claude/worktrees/g0021-stack-e2e-ovtp-ops` (`goal/g0021-stack-e2e-ovtp-ops`, actif)
- **Services `ovtp-ops` (préexistants, préservés intact)** : `ovtp-ops-postgres-1`, `ovtp-ops-keycloak-1`, `ovtp-ops-sso-proxy-1` (`127.0.0.1:18440`), `ovtp-ops-sso-admin-1` (`127.0.0.1:18441`), réseau `ovtp-identity`, volume `ovtp_ops_public_ca`.
- **Banc Docker Unleash (préexistant)** : `unleash-bench-m4b-20261125` (cache unique `/cargo-target/shared`).
- **Processus locaux Unleash lancés par cette mission** : aucun à ce stade.
