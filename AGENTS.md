# OVPT Unleash — consignes des agents de développement

Ce fichier fait foi pour tous les agents (Codex, Claude Code via `CLAUDE.md`, Antigravity avec `GEMINI.md`). Il est court : les détails sont dans les documents cités, à lire avant d'agir.

## 1. Le projet et son état

OVPT Unleash est un orchestrateur local d'agents et de procédures réutilisables : daemon Rust par utilisateur, SQLite, sessions durables, workers éphémères, workflows bornés, skills et contrats versionnés, Git et worktrees, GUI et TUI à parité, automatisation navigateur, modèles cloud et locaux, AI-Guard. Produit open source sous licence Apache-2.0, visé comme V1 distribuable.

La **révision R7** de `.claude/` fixe les contrats. Dans le dépôt de réalisation, le socle M0 est intégré à `dev` et décrit dans `qualification/m0/exit.md`. Le programme `.claude/state/goals/g0000-v1/goal.md` indique le jalon actif et ses preuves. Les tests non exécutés restent `not_run`.

## 2. Ordre de lecture

1. Ce fichier, puis [`.claude/brief/revision-2026-11-16-r7.md`](.claude/brief/revision-2026-11-16-r7.md) (décisions en vigueur).
2. [`.claude/brief/invariants.md`](.claude/brief/invariants.md) (65 invariants confirmés) et [`.claude/README.md`](.claude/README.md) (autorités documentaires).
3. [`.claude/dev/goal-protocol.md`](.claude/dev/goal-protocol.md), [`.claude/dev/m0-kickoff.md`](.claude/dev/m0-kickoff.md), [`.claude/dev/definition-of-done.md`](.claude/dev/definition-of-done.md).
4. Pour une tâche : la feature concernée dans `.claude/features/Fnnn-*/` (requirements, technical-design, interfaces, dependencies, acceptance, tests), puis les contrats canoniques qu'elle cite.

## 3. Autorités

En cas de divergence : invariants confirmés > ADR acceptés et contrats canoniques > features > résumés > audits (historiques). Contrats canoniques : `session-model` (Agent/Invocation/Attempt), `workflow-dsl` + `state-machines` (exécution), `ipc-and-apis` + `schemas/` (wire), `sqlite-design` (stockage), `shared-knowledge` + schéma discovery (provenance), `skills-contract-model` (bindings), `workflow-data-iteration` (profil v1.2), `model-routing` (historique et données dérivées). Si le code révèle une erreur de contrat : corriger le dossier dans le même goal ([règles du dossier](.claude/rules/design-dossier.md)), jamais contourner en silence. Un invariant `INV-…` ne change que sur décision de Louis.

## 4. Invariants à ne jamais casser (résumé)

- Cœur applicatif et système en **Rust** ; bibliothèques existantes et HTML/CSS autorisés ; aucune règle métier, transition ou autorisation dans un client (GUI, TUI, CLI).
- **Un daemon, une autorité, un ledger par utilisateur OS** ; GUI, TUI et CLI sont des clients reconnectables des mêmes opérations.
- **Admission globale 5 par défaut, 50 au maximum**, partagée par invocations d'agents, workers de replay et probes ; jamais de sixième place cachée.
- **Hiérarchie N+2 / N+1 / N** ; le harness exécute seul les transitions ; une définition engagée ne change pas en cours de run (frontière de migration = le Run).
- **Effets externes** : intention durable, autorisation, dispatch, observation, issue inconnue, réconciliation ; une issue inconnue n'est jamais un succès ni un retry automatique.
- **Contrats fermés et versionnés** ; claims, observations et jugements séparés ; une preuve attendue n'est jamais déclarée acquise sans exécution réelle.
- **Replay sans modèle** et **supervision par blocs** distincts ; `model_policy=forbidden` interdit tout appel modèle transitif ; `local_only` interdit tout repli cloud.
- **Parité fonctionnelle GUI/TUI complète** (58 groupes `PAR-…`) ; GUI et TUI soignées et accessibles.
- **Secrets** jamais dans les logs, le contexte d'un modèle, les arguments de commande ou le dépôt.
- `.claude/` est la référence documentaire : le produit ne le lit jamais à l'exécution et n'en stocke rien dedans.

## 5. Décisions techniques arrêtées

Rust 1.94.1 (`rust-toolchain.toml`), édition 2024, MSRV = toolchain ; Tokio ; `rusqlite` avec SQLite embarquée, writer unique sur thread dédié ; `serde` avec `deny_unknown_fields`, digests RFC 8785 + SHA-256 ; `thiserror` dans les bibliothèques ; `tracing` ; `clap` 4 ; TUI Ratatui + Crossterm ; GUI Tauri 2 avec renderer React + TypeScript strict (types générés par ts-rs) ; clients modèles écrits par Unleash (`reqwest` + `rustls`) ; navigateur `fantoccini` sur Chrome for Testing ; crates `unleash-*` du [découpage canonique](.claude/architecture/rust-workspace.md), dont `unleash-client` pour l'accès au daemon. Détails et raisons : ADR de `.claude/architecture/adr/`.

## 6. Disposition du dépôt

```text
crates/unleash-*/        crates du produit (workspace Cargo racine, créé en M0)
apps/gui-renderer/       renderer React/TypeScript (hors workspace Cargo)
spikes/                  expériences M0, exclues du workspace
qualification/           rapports M0 (m0/) et preuves réelles (evidence/EV-….json)
tools/design-package/    sync.py, regen.py, validate.py (outillage du dossier)
.claude/                 dossier de conception + outillage des agents ; worktrees sous .claude/worktrees/
.agents/ .codex/         skill et règles pour Codex/Antigravity ; agents Codex
```

## 7. Comment travailler

- **Goal autonome** : un objectif donné par `/goal …` (Claude Code, Antigravity), `$unleash-goal …` (Codex) ou un message commençant par `GOAL:` est conduit selon le [protocole de goal](.claude/dev/goal-protocol.md) : cadrage, plan, délégation, vérification indépendante, intégration, journal dans `.claude/state/goals/<goal-id>/`.
- **Choix du modèle** : l'agent root choisit pour chaque délégation le niveau `frontier`, `strong`, `standard` ou `fast` selon [le routage](.claude/dev/model-routing.md) et le consigne dans le journal.
- **Worktrees** : uniquement sous `.claude/worktrees/<goal-id>-<task-id>`, nulle part ailleurs ([règle](.claude/rules/worktrees.md)). Un worktree = une tâche = un seul agent écrivain.
- **Suivi** — après chaque transition, mettre à jour les fiches et régénérer `.claude/state/current-state.md` selon le [protocole de goal](.claude/dev/goal-protocol.md#suivi-des-travaux-journal-et-reprise). Retirer branches intégrées, worktrees et caches arrivés en fin d’usage selon leur [cycle de vie](.claude/dev/worktrees.md).
- **Handoff & Traçabilité (règle globale permanente)** — appliquer sans rappel [`.claude/rules/handoff-traceability.md`](.claude/rules/handoff-traceability.md) : maintenir [`HANDOFF.md`](HANDOFF.md) à jour (identité ISO-8601/SHA/`git status`, journal chronologique, preuves réelles exécutées, état des tâches, inventaire exact des ressources actives) et refléter l'état dans `.claude/state/current-state.md`. En cas d'écriture autorisée dans `/Volumes/personal_folder/ovtp-ops`, mettre également à jour `/Volumes/personal_folder/ovtp-ops/HANDOFF.md`.
- **Retex** — à la suite d’une correction de Louis, d’une preuve invalidée ou d’un blocage qui revient, appliquer le [skill `retex`](.claude/skills/retex/SKILL.md) avant de reprendre l’action concernée.
- **Tests d'abord** pour chaque exigence `REQ-…` : écrire le test `T-…` du dossier, le voir échouer, implémenter ([règles de test](.claude/rules/testing.md)).
- **Avant la V1 publiable** (décision de Louis du 28 au 29 novembre 2026) : ni héritage (`legacy`), ni rétrocompatibilité, ni migration de base de données ([ADR-23](.claude/architecture/adr/ADR-23-current-database-schema.md)) ; les contrats versionnés retenus pour la V1 suivent leurs propres exigences. Les données de développement sont perdues d'avance : un outil d'amorçage maintenu avec les contrats (livré : `unleash dev seed`, `crates/unleash-cli/src/dev_seed/`) les repose. Le sujet rouvre une fois la V1 disponible.
- **Intégration opt-in AIFM / Hector, parallélisation NATS JetStream et `Hector Local Pro`** (décisions de Louis du 6 décembre 2026, [ADR-25](.claude/architecture/adr/ADR-25-universal-aifm-hector-execution.md) · [ADR-26](.claude/architecture/adr/ADR-26-event-scale-redundancy-nats.md) · [worker-missions-v2](.claude/specs/worker-missions-v2.md)) : Unleash reste 100 % autonome Apache-2.0 par défaut (zéro dépendance obligatoire dans `unleashd`, `unleash-client`, `unleash-tui` ou `unleash-gui`, ni aucune dépendance NATS/PostgreSQL dans les crates Unleash). En mode opt-in worker (`crates/unleash-aifm-bootstrap`, `unleash worker {bootstrap,claim-start,run,resume,pair}`), Unleash + `AI-Guard` forment le socle universel d’exécution confinée d’AIFM, d’Hector (`edition-aifm-onprem` et `edition-cloud-b2c`) et de `Hector Local Pro` (`allow_external=false`), sous modèle **Worker Zero-Secret** (relais LLM `C14`, zéro clé LLM ni token OAuth dans le worker), boucle **`GuardPort v1.1 (approval_v1)`** avec checkpoint et libération immédiate du Pod, et profils **`per_event` / `micro_batch`** (1 workflow = 1 entreprise, isolation par item + DLQ + circuit-breaker + `INV-035`, orchestrés au-dessus d’Unleash par AIFM `C12` sur **NATS JetStream + PostgreSQL HA**). Priorité #1 : qualification croisée sans mocks contre vrai `AIFM C12` + NATS JetStream + vrai `ai-guard`.
- **Interface Web distante opt-in (`unleash-web`)** (décision de Louis du 7 décembre 2026, [ADR-27](.claude/architecture/adr/ADR-27-remote-web-ui.md) · [remote-web-ui](.claude/specs/remote-web-ui.md)) : pour accéder à distance au même renderer `apps/gui-renderer` d’une instance `unleashd` persistante H24 (ex. sandbox cloud `AI-Guard`), un hôte Rust opt-in `unleash-web` (`unleash web serve`) sert les assets + les 200 opérations autorisées + SSE `/api/v1/events` (`webBridge.ts` sur `TransportAdapter`), sans ouvrir de port TCP dans `unleashd`. Cinq profils d’authentification configurables derrière HAProxy/Nginx/AI-Guard (`local -> none`, `none` distant opt-in explicite, `one_time_code`, `password` Argon2id, `oidc` Keycloak PKCE + `trusted_proxy` optionnel), politiques fail-closed (HTTPS hors loopback, anti-CSRF/Origin, CSP stricte, rate-limiting, secrets hors navigateur par défaut).
- **Règles de code** : [Rust](.claude/rules/rust.md), [renderer GUI](.claude/rules/gui-renderer.md). Commits au format Conventional Commits citant les `REQ-…`.
- **Interfaces**. Lire et appliquer le [design system OVPT d’Unleash](.claude/design/visual-design-system.md) avant tout changement GUI ou TUI. Inventorier le rendu et les composants existants, puis vérifier l’accessibilité et les dimensions applicables.
- **Git** : `main` = releases (jamais modifiée ni poussée sans demande de l'utilisateur) ; `dev` = intégration, poussée sur `origin` (GitHub) après chaque goal intégré et vert, jamais en force ; `goal/…` et `task/…` restent locales. Vérifier la CI de `dev` après chaque push.
- **Tests payants** : uniquement des tests live marqués `#[ignore]`, lancés avec `UNLEASH_LIVE_TESTS=1`, sur les seuls modèles `claude-haiku-5-5` et `gpt-6-luna`, dans le plafond `UNLEASH_LIVE_TEST_BUDGET_USD` ; clés `UNLEASH_DEV_*` lues dans `.env` par le testkit (`dotenvy`), jamais affichées ni committées ; jamais en CI ; aucun test avec un modèle intelligent (sol, astra, fable, opus, sonnet).

## 8. Commandes

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --no-deps
cargo deny check                          # dépendances (installer : cargo install --locked cargo-deny)
python3 tools/design-package/validate.py .   # dossier : doit finir sur « 0 errors »
python3 tools/design-package/sync.py .       # après modification d'exigences, questions, ADR, risques
python3 tools/design-package/regen.py .      # manifest et CHECKSUMS.sha256, toujours en dernier avant validate
```

Ne jamais annoncer un passage sans avoir lu la sortie réelle de la commande.

## 9. Interdits sans demande explicite de l'utilisateur

push sur `main`, push forcé, tag, publication ou release ; appel payant à un modèle hors `claude-haiku-5-5`/`gpt-6-luna`, OAuth réel, achat, envoi de message ; affichage, copie ou commit d'un secret (`.env`) ; secrets autres que les clés de dev de `.env` ; modification d'un invariant ; réécriture d'historique (`reset --hard` sur `main`, `push --force`) ; installation système (`sudo`, gestionnaires de paquets globaux) ; édition manuelle du manifest ou des checksums ; écriture d'état runtime du produit dans `.claude/`.

## 10. Environnement de ce poste

- **Builds et tests locaux (cache unique obligatoire)** : charger [tools/bench/env.sh](tools/bench/env.sh) et utiliser le [banc Docker partagé](.claude/rules/rust.md#exécution-locale-dans-docker) (`unleash-bench-m4b-20261125`) avec **un seul** `CARGO_TARGET_DIR=/cargo-target/shared`, `CARGO_HOME=/cargo-home`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0` et `CARGO_PROFILE_TEST_DEBUG=0` (sérialisé via verrou, jamais de `/cargo-target/<tâche>` ni de conteneur QA supplémentaire). Pour un contrôle natif macOS dédié, utiliser l’unique `CARGO_TARGET_DIR=/Volumes/Home/MacStudioData/Caches/unleash-cargo-target`. Pour le renderer sur SSD APFS, réutiliser l’unique répertoire `/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer` (`rsync --delete --exclude node_modules`) avec le magasin partagé `/Volumes/Home/MacStudioData/Caches/pnpm-store`. **Interdit** de créer des copies `target*`, `node_modules` ou `sandbox` par agent/audit dans `~/audits/`, `/tmp/` ou sur SMB. Utiliser `sh tools/bench/clean-caches.sh --status` pour auditer l’espace.
- Le dépôt est sur un **partage réseau SMB**. Conserver `git config core.fileMode false`.
- Respecter les consignes shell globales de l'utilisateur lorsqu'elles existent (préfixe de commande imposé).
