# Démarrage rapide en 5 minutes (`Quickstart`)

Ce guide vous emmène d'un clone propre jusqu'à votre premier workflow exécuté sur le vrai daemon `unleashd` et visible dans l'interface Web ou la TUI.

## 1. Vérifier votre poste (`make doctor`)

```sh
make doctor
```

`make doctor` contrôle :
- la toolchain Rust (`rustc` / `cargo`, alignée sur [`rust-toolchain.toml`](../rust-toolchain.toml)) ;
- `node`, `pnpm`, `python3`, `curl`, `openssl` ;
- la disponibilité des ports locaux (`WEB_PORT=7432`, `DOCKER_WEB_PORT=17433`) ;
- la présence éventuelle de [`tools/bench/env.sh`](../tools/bench/env.sh) (caches locaux sur poste dédié) ;
- les outils optionnels (`docker compose`, `kubectl`, stacks sœurs `OVTP_OPS_DIR` et `AI_GUARD_DIR`).

## 2. Lancer Unleash (`make quickstart`)

```sh
make quickstart
```

En une commande :
1. Compile `unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker` et `apps/gui-renderer/dist` si absents (`REBUILD=1` pour forcer).
2. Amorce de manière idempotente une base SQLite de démonstration dans `$(DATA_ROOT)` (défaut : `$HOME/.unleash-dev`, jamais dans le dépôt ; `--rendezvous-dir` créé en mode `0700` portable macOS & Linux).
3. Démarre `unleashd` + `unleash web serve` en arrière-plan (`127.0.0.1:7432`, `auth_mode = none` avec jeton de lancement `0600` dans `$(DATA_ROOT)/runtime/unleash-web.launch-token`).
4. Attend `GET /api/v1/auth/status` HTTP `200`, exécute un smoke check CLI (`status`, `project list`) et affiche l'encadré de connexion.

> [!TIP]
> Si le port `7432` est déjà pris sur votre machine, surchargez simplement :
> ```sh
> make quickstart WEB_PORT=7442
> ```

## 3. Exécuter un premier parcours complet (`make demo`)

```sh
make demo
```

Sans aucune clé API, `make demo` exécute un parcours déterministe complet :
1. Création d'un projet (`CreateProject`) ;
2. Assignation d'une mission (`AssignMission`) ;
3. Validation RFC 8785, publication immuable et exécution d'un workflow `unleash.workflow.v1.2` jusqu'à `succeeded`.

Si `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` ou `GOOGLE_API_KEY` est exportée dans votre session shell (en RAM uniquement, jamais écrite sur disque), `make demo` enregistre également un profil temporaire, exécute un tour conversationnel réel puis nettoie ensuite l'entrée éphémère du trousseau OS.

## 4. Ouvrir la TUI ou la Web UI

- **Navigateur** : ouvrez le lien `http://127.0.0.1:7432/#unleash_launch=…` affiché par `make quickstart` (ou votre `WEB_PORT` ; le jeton `0600` est aussi dans `$(DATA_ROOT)/runtime/unleash-web.launch-token`).
  ![Dialogue multi-LLM dans l'interface Web](assets/chat-multi-llm.png)
- **TUI Ratatui (parité complète)** :
  ```sh
  make up-tui
  ```
- **CLI directe sur le socket local** :
  ```sh
  make status
  make test-quick   # Smoke test < 30s (santé, projet, dry-run workflow, sauvegarde)
  make backup       # Déclenche une sauvegarde manuelle RequestBackup
  make down         # Arrêt propre sans processus orphelin
  ```

## Prochaine étape

Passez au [Guide Workflows](workflows.md) ou exécutez l'un des [8 exemples guidés](../examples/README.md).
