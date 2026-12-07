# Architecture Decision Records

Les ADR ci-dessous documentent options, risques, coûts de complexité et critères de décision. Les ADR-01 à ADR-19 ont été acceptés le 16 novembre 2026 par l’arbitrage délégué de Louis et consignent leur amendement R7. Le statut confirmé est réservé aux invariants utilisateur. Une décision acceptée se révise par un ADR de supersession. ADR-15 à ADR-17 consignent les clarifications R2–R5 et leurs solutions techniques. ADR-18 et ADR-19 portent les contrats R6. [Révision R7](../../brief/revision-2026-11-16-r7.md)

| ID | Sujet | Statut |
| --- | --- | --- |
| ADR-01 | [SQLite et modèle d’état](ADR-01-sqlite-persistence.md) | Accepté avec amendement (R7) |
| ADR-02 | [Événements et dispatch durable](ADR-02-event-architecture.md) | Accepté avec amendement (R7) |
| ADR-03 | [GUI Tauri 2 + React/TypeScript et parité des interfaces](ADR-03-rust-gui.md) | Accepté avec amendement (R7) ; tranche Q-02 |
| ADR-04 | [Moteur de workflows et frontière de migration](ADR-04-workflow-semantics.md) | Accepté avec amendement (R7) ; tranche Q-03 |
| ADR-05 | [Sessions durables et incarnations éphémères](ADR-05-durable-sessions.md) | Accepté avec amendement (R7) |
| ADR-06 | [Skills et rôles persistants](ADR-06-skill-role-registry.md) | Accepté avec amendement (R7) |
| ADR-07 | [Contrats de sortie et preuves](ADR-07-contract-enforcement.md) | Accepté avec amendement (R7) |
| ADR-08 | [Connaissances partagées et discovery](ADR-08-knowledge-index.md) | Accepté avec amendement (R7) |
| ADR-09 | [Git, worktrees et intégration](ADR-09-git-worktrees.md) | Accepté avec amendement (R7) ; tranche Q-10 |
| ADR-10 | [Autorisation, isolation et AI-Guard](ADR-10-ai-guard-boundary.md) | Accepté avec amendement (R7) ; tranche Q-04, preuve EXT-GUARD restante |
| ADR-11 | [Abstraction des modèles API](ADR-11-model-api-abstraction.md) | Accepté avec amendement (R7) ; tranche Q-07 |
| ADR-12 | [Frontières N+2 / N+1 / N](ADR-12-hierarchy.md) | Accepté avec amendement (R7) |
| ADR-13 | [Concurrence, fairness et budgets](ADR-13-scheduler-budget.md) | Accepté avec amendement (R7) ; tranche Q-15 |
| ADR-14 | [Données locales, open source, plateformes et distribution](ADR-14-local-data-oss.md) | Accepté en R7 pour Q-06, Q-11 et Q-16. Règle de contribution révisée par l'ADR-20 |
| ADR-15 | [Rust pragmatique et parité GUI/TUI](ADR-15-interface-parity-and-pragmatic-rust.md) | Contraintes R2 confirmées ; solutions acceptées avec amendement (R7) |
| ADR-16 | [Automatisations et supervision par blocs](ADR-16-reusable-automation-and-supervision.md) | Besoins R3/R5 confirmés ; mécanismes acceptés avec amendement (R7) |
| ADR-17 | [Fournisseurs de modèles locaux](ADR-17-local-model-providers.md) | Besoin R4 confirmé ; mécanismes acceptés avec amendement (R7) |
| ADR-18 | [Itération bornée sur données et diagnostic bloqué](ADR-18-bounded-data-iteration.md) | Proposé en R6 ; accepté avec amendement (R7) |
| ADR-19 | [Paquet de conception contrôlable par une application](ADR-19-design-package-ingestion.md) | Proposé en R6 ; accepté avec amendement (R7) |
| ADR-20 | [Mention Signed-off-by facultative](ADR-20-contribution-signoff.md) | Accepté le 25 novembre 2026 pour les contributions (Q-06) |
| ADR-25 | [Socle d’exécution universel AIFM / Hector (`worker-missions.v2`) et compagnon `Hector Local Pro`](ADR-25-universal-aifm-hector-execution.md) | Accepté le 6 décembre 2026 sur décision de Louis (opt-in, sans modification d’invariant) |
| ADR-26 | [Parallélisation événementielle haute volumétrie, redondance et bus NATS JetStream (`worker-missions.v2`)](ADR-26-event-scale-redundancy-nats.md) | Accepté le 6 décembre 2026 sur décision de Louis (opt-in, sans modification d’invariant) |
| ADR-27 | [Interface Web distante opt-in (`unleash-web`), modes d’authentification et sécurité réseau](ADR-27-remote-web-ui.md) | Accepté le 7 décembre 2026 sur directive de Louis (opt-in, sans modification d’invariant) |

## Propositions ouvertes et numérotation

- [ADR-21](ADR-21-mysql-persistence.md) (`proposé`) couvre l’option MySQL distante, l’exclusivité d’écriture et la qualification du second moteur de stockage : SQLite reste le moteur par défaut (`INV-033`), les `23` tests `t_f002_mysql_*` attendent une infrastructure MySQL 8.4 TLS dédiée (`EXT-MYSQL`).
- **Numéro d’ADR `22` réservé (non matérialisé)** : ce numéro a été cité historiquement dans le journal M3 lors de discussions précédant [ADR-23](ADR-23-current-database-schema.md) ; aucun fichier de décision numéroté `22` n’a été émis ni accepté, sans perte de décision (l’index compte vingt-six fichiers `ADR-01`..`ADR-21`, `ADR-23`, `ADR-24`, `ADR-25`, `ADR-26` et `ADR-27`).

## Procédure d’adoption

Un responsable lit l’ADR avec ses sources et tests, documente les points réfutés ou acceptés, puis enregistre une décision datée avec son autorité. Le statut d’une décision suit `proposed → accepted → superseded` ; l’en-tête d’un ADR accepté porte « Statut : accepté … » et le catalogue la même valeur. Les décisions qui changent un invariant restent un arbitrage du porteur. Les choix ordinaires d’implémentation conformes ne créent pas de gate humain permanent.

Une supersession conserve l’ADR ancien et pointe vers le nouveau. Toutes les questions du [registre](../../brief/open-questions.md) sont tranchées en R7 ; ce qui reste est de la preuve à produire (gates `EXT-*` et `GATE-*` de la [readiness checklist](../../plans/readiness-checklist.md)), dont EXT-GUARD pour AI-Guard, et non une décision en attente. Les versions effectives de runtime sont enregistrées dans les bundles, indépendamment du statut documentaire d’un ADR.

## Décision du 28 novembre 2026

[ADR-23](ADR-23-current-database-schema.md) fixe la création du schéma courant sur base vide et remplace les clauses de migration de base pré-V1.

## Décision du 6 décembre 2026

- [ADR-25](ADR-25-universal-aifm-hector-execution.md) (`accepté`) généralise le canal opt-in de [ADR-24](ADR-24-aifm-worker-pull.md) vers le contrat `worker-missions.v2` ([spécification](../../specs/worker-missions-v2.md)) pour faire d’Unleash + `AI-Guard` le socle universel d’exécution confinée d’AIFM, d’Hector (`edition-aifm-onprem` et `edition-cloud-b2c`) et du compagnon desktop `Hector Local Pro` (`allow_external=false`), avec modèle Worker Zero-Secret (relais LLM `C14`), dépôt d’artefacts `C07`, streaming `C12/C21`, et boucle `GuardPort v1.1 (approval_v1)` avec checkpoint et libération immédiate du Pod (étendant la clause `none_accepted` d’[ADR-10](ADR-10-ai-guard-boundary.md) sur capacité négociée et qualifiée), tout en préservant à 100 % l’autonomie open source par défaut d’Unleash.
- [ADR-26](ADR-26-event-scale-redundancy-nats.md) (`accepté`) fixe l’architecture de parallélisation événementielle haute volumétrie (10 000+ événements) et de redondance au-dessus d’Unleash : intégration immédiate de **NATS JetStream** en bus d’ingestion/file répliquée partitionnée par entreprise en complément de **PostgreSQL HA** (autorité durable, déduplication `(tenant_id, workflow_id, event_id)`, verrous `ordering_key`, budget `C11`), propriété stricte `1 workflow = 1 entreprise`, deux profils (`per_event` et `micro_batch` `for_each` v1.2 borné à 1 000 items), isolation par item + DLQ + circuit-breaker + `INV-035`, résolution de version au dispatch et supervision UI agrégée — sans aucune dépendance NATS/PostgreSQL dans Unleash ni remise en cause de son autonomie locale.

## Décision du 7 décembre 2026

- [ADR-27](ADR-27-remote-web-ui.md) (`accepté`) crée le mode opt-in **Interface Web distante (`unleash-web`)** ([spécification](../../specs/remote-web-ui.md)) servant le même renderer `apps/gui-renderer` (`webBridge.ts` implémentant `TransportAdapter`) pour une instance `unleashd` persistante H24 (notamment en sandbox cloud `AI-Guard`), avec 5 profils d’authentification configurables (`local -> none`, `none` distant opt-in, `one_time_code`, `password` Argon2id, `oidc` Keycloak PKCE + `trusted_proxy` optionnel derrière HAProxy/Nginx/AI-Guard), durcissement fail-closed (HTTPS/TLS, anti-CSRF/Origin, CSP stricte, rate-limiting, liste blanche des 200 opérations, secrets hors navigateur par défaut) et zéro impact sur `unleashd`, `unleash-gui` ou `unleash-tui`.

## Proposition du 2 décembre 2026

- [ADR-24](ADR-24-aifm-worker-pull.md) (`proposé`) fixe le bootstrap et l'exécution opt-in des workers éphémères depuis AIFM C12 sans dépendance obligatoire (produit autonome par défaut, `unleash-aifm-bootstrap` absent des dépendances d'exécution de `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui`), la séparation stricte entre configuration de confiance et contenu de mission, l'épinglage `abc@7`/`abc@8`, le démarrage at-most-once (`claim-start`) et la soumission/réconciliation de revue (`review-context` / `review-report`). Les tranches 1 & 2 (`g0010`) et les durcissements Piste C (`g0011-v1-qualif` : `R7-011`, reprise `/acknowledge` multi-restart, canonisation flottante CPython, `fstat`) sont intégrés sur `dev`, en attente de qualification croisée AIFM/AI-Guard avant ratification.

## Décisions R6

- [ADR-18](ADR-18-bounded-data-iteration.md) : itération de données bornée, curseurs et diagnostic sous blocage.
- [ADR-19](ADR-19-design-package-ingestion.md) : paquet documentaire structuré, ingestion et séparation des preuves.

Les corrections R6 de singleton utilisateur, générations de commande, probes, claims, provenance et droits des dérivés précisent les ADR existants ; elles ne sont pas des décisions utilisateur tacitement adoptées et sont acceptées en R7 avec les ADR qu’elles précisent. Le registre détaillé de revue conserve auteur, objection, alternative, correction et recette.
