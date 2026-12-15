# ADR-25 — Socle d’exécution universel AIFM / Hector (`worker-missions.v2`) et compagnon `Hector Local Pro`

**Statut : accepté le 6 décembre 2026 sur décision directe de Louis (arbitrage complet `/grill-me`, 6 branches ; complète [ADR-10](ADR-10-ai-guard-boundary.md) et [ADR-24](ADR-24-aifm-worker-pull.md) sans modifier aucun invariant confirmé ; qualification croisée sans mocks ouverte).**

## Contexte et principe d’autonomie préservé

[ADR-24](ADR-24-aifm-worker-pull.md) a établi le premier canal opt-in de pull worker depuis AIFM `C12` (`crates/unleash-aifm-bootstrap`, Tranches 1 & 2 livrées sur `dev` pour le scénario `commit_review` `abc@7`). Le 6 décembre 2026, Louis décide d’étendre le rôle d’Unleash (associé à `AI-Guard`) en **socle universel d’exécution agentique, d’automatisation, de sandboxing et de contrôle d’effets** pour :

- **AIFM** (`ovpt-aifm@0a2d7c5c2e3a27ddb61e09cd7e02cf1b5084f5b4`, `docs/adr/0011-socle-execution-ai-guard-unleash.md` et `docs/specs/worker-execution-v2.md`) ;
- **Hector On-Premise** (`edition-aifm-onprem`) et **Hector Cloud B2C** (`edition-cloud-b2c`, `ovpt-hector@b7c015d1a374c9384c84b14ff68029e38408a42e`, `docs/adr/0007-hector-front-b2c-sur-aifm.md`) ;
- Le compagnon desktop **`Hector Local Pro`** (`HCT-098`..`100`).

**Garantie absolue d’autonomie Apache-2.0 préservée.** OVPT Unleash demeure intégralement autonome open source par défaut (`F001`, `F005`, `F015`, [ADR-14](ADR-14-local-data-oss.md), [ADR-24](ADR-24-aifm-worker-pull.md)) : aucun déploiement local d’utilisateur final (`unleashd`, `unleash-client`, `unleash-tui`, `unleash-gui`) ne dépend d’AIFM, d’Hector ou d’AI-Guard et n’initie de connexion sortante sans activation explicite. Toute la logique d’intégration reste confinée dans des modules opt-in (`crates/unleash-aifm-bootstrap`, backend modèle opt-in `aifm_c14_relay`, capacité négociée `approval_v1` dans l’adaptateur `GuardPort`). Aucun invariant `INV-*` n’est modifié.

## Décisions

### 1. Généralisation opt-in de `unleash-aifm-bootstrap` vers `worker-missions.v2`

Le client opt-in `crates/unleash-aifm-bootstrap` conserve le protocole durci de [ADR-24](ADR-24-aifm-worker-pull.md) (séparation confiance/mission, relecture confinée de `bearer_token_path` à chaque `POST`, démarrage `at-most-once` via `/claim-start`, `INV-046`, `INV-052`) et l’étend au champ typé `mission_kind` de `worker-missions.v2` :

- `workflow_run` : exécution d’un workflow versionné `unleash.workflow.v1.2` ;
- `automation_replay` : exécution de procédures réutilisables et rapports récurrents (`F019`, replay sans modèle ou mode `supervised`) ;
- `code_diagnostic_j05` : diagnostic, tests et diff/patch sur snapshot isolé via `unleash-process-host` ;
- `web_research` : recherche et extraction sourcées via `unleash-browser` sous contrôle egress `AI-Guard` (`connect-permits` durables) ;
- `commit_review` : continuité stricte avec la recette `abc@7` ([aifm-worker-pull.md](../../specs/aifm-worker-pull.md)).

Les requêtes RAG simples et Conseils purement conversationnels restent traités sur la voie rapide directe d’AIFM (`C10/C11/C14`) sans démarrer de worker Unleash.

### 2. Modèle « Worker Zero-Secret », relais LLM `C14`, artefacts `C07` et événements `C12/C21`

Lorsqu’Unleash s’exécute comme worker confiné pour AIFM/Hector, aucune clé API de fournisseur LLM (OpenRouter, BYOM client) ni aucun jeton OAuth utilisateur (Gmail, Outlook, Drive, Slack, GitLab, etc.) n’est jamais monté, passé en variable d’environnement ou stocké dans le worker (`INV-052`) :

- **Backend modèle opt-in `aifm_c14_relay`** : dans `unleash-model-router`, le backend `aifm_c14_relay` (activé uniquement en mode worker AIFM) achemine les appels LLM exclusivement vers `POST /internal/v1/worker-missions/llm-relay` sur le canal mTLS `C12`, authentifié par le jeton Pod relu dynamiquement et décompté en temps réel sur le budget `C11`.
- **Dépôt d’artefacts structurés (`C07`)** : les livrables produits par le worker (rapports, exports, diffs, pièces) sont déposés de façon idempotente avec SHA-256 via `POST /internal/v1/worker-missions/artifacts` (au-delà de la limite 32 KiB Markdown du seul `review-report`).
- **Streaming d’événements bornés (`C12/C21`)** : les jalons d’exécution sans secret ni contenu documentaire brut sont publiés vers `POST /internal/v1/worker-missions/events`.

### 3. Activation qualifiée de `GuardPort v1.1 (approval_v1)` et boucle Checkpoint + Libération immédiate du Pod

La présente décision étend la clause 3 de l’amendement R7 de [ADR-10](ADR-10-ai-guard-boundary.md) : la restriction `none_accepted` demeure le défaut fail-closed tant que la capacité `approval_v1` n’est pas négociée et qualifiée ; lorsque le profil `GuardPort v1.1 (approval_v1)` est explicitement négocié avec `AI-Guard` :

1. Sur un verdict `require_approval` lié au digest canonique de l’action et corrélé à `AIFM C15`, `ActionBroker` suspend l’étape sans aucun dispatch.
2. Le client opt-in `unleash-aifm-bootstrap` persiste un **checkpoint vérifié** auprès d’AIFM (`POST /internal/v1/worker-missions/checkpoint`) portant l’`approval_request_id`, puis termine proprement le worker (`waiting_human_approval`) afin qu’`AI-Guard` arrête et libère immédiatement le Pod 1 (zéro ressource immobilisée pendant l’attente humaine).
3. Après validation humaine dans Hector ou la Console AIFM (`C15`, revalidée `C04`), une nouvelle tentative démarre un **Pod 2 éphémère vierge** invoquant la sous-commande opt-in `unleash worker resume --aifm-config <chemin>` (ou `unleash worker mission` avec `AIGUARD_EXECUTION_MODE=resume` lorsqu’il est lancé par un Job Kubernetes `worker-v2*` AI-Guard, `OPUS-027`, qui délègue au même pipeline `worker resume`), recharge le checkpoint vérifié depuis `C12`, revalide le reçu d’approbation `C15`/`GuardPort v1.1`, et exécute l’effet approuvé **au plus une fois** via le Tool Proxy `C15`/Hector (ou consigne l’état `UNKNOWN` réconciliable en cas d’issue incertaine, sans jamais relancer aveuglément).

### 4. Profil opt-in appairé `Hector Local Pro` (`allow_external=false`)

Pour servir le compagnon desktop **`Hector Local Pro`** (`edition-cloud-b2c`, `HCT-098`..`100`), Unleash expose un profil opt-in d’appairage local :

- **Appairage 1 clic** : sous-commande opt-in `unleash worker pair (--hector-intent-file <chemin> | --hector-intent-stdin)` établissant une identité mTLS locale liée au `(account, tenant, generation)`.
- **Pull sortant uniquement** : aucune écoute réseau entrante sur le poste utilisateur ; le daemon consomme `worker-missions.v2` par pull mTLS sortant.
- **Souveraineté locale stricte (`allow_external=false`)** : l’inférence s’exécute exclusivement via les fournisseurs locaux d’[ADR-17](ADR-17-local-model-providers.md) (`Ollama`, `llama.cpp`, `LM Studio`), avec refus fermé et zéro repli vers un fournisseur cloud si le modèle local est indisponible.
- **Confinement local `AI-Guard`** : le worker local opère sous confinement `AI-Guard` (Docker/Podman rootless ou mode `strict` OS Seatbelt/bubblewrap).

### 5. Priorité #1 : qualification croisée sans mocks (`AIFM-031` / `AIFM-032` / `EXT-GUARD`)

Les développements de `worker-missions.v2` visent en priorité le **premier banc d’intégration réel sans mocks** contre le vrai serveur `AIFM C12` et le vrai binaire `ai-guard` fusionné sur `main` (`AIFM-031`), suivi de la qualification Cloud multi-tenant (`1 Pod = 1 tentative d’un tenant`, `gVisor`/`Kata`, warm-pool vierge, `unleash-browser` sous egress permits) et du profil `Hector Local Pro` (`AIFM-032`). Les preuves réelles restent enregistrées sous `qualification/evidence/` sans jamais promouvoir un test `not_run` en preuve acquise.

## Conséquences et contrat

La spécification détaillée des profils, points de terminaison opt-in, machines d’états et critères de qualification croisée est consignée dans [worker-missions-v2.md](../../specs/worker-missions-v2.md) (complétant [aifm-worker-pull.md](../../specs/aifm-worker-pull.md) et [ai-guard.md](../../specs/ai-guard.md)). Le mandat d’implémentation amont correspondant est référencé côté AIFM dans `ovpt-aifm/docs/agents/prompt-unleash-execution-v2.md`.
