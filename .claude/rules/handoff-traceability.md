# Règle globale obligatoire : Handoff & Traçabilité irréprochable

**Obligation permanente applicable sans rappel à tous les agents et sous-agents** (Codex, Claude Code, Antigravity, agents de revue et d'intégration) intervenant sur OVPT Unleash.

## 1. Principe et cadence continue obligatoire

La mise à jour du handoff dans [`HANDOFF.md`](../../HANDOFF.md) (et son reflet dans [`.claude/state/current-state.md`](../state/current-state.md) via les fiches [`.claude/state/goals/`](../state/goals/) et `python3 tools/design-package/current_state.py .`) s'effectue **en continu à chaque étape** — **jamais uniquement en fin de session** — afin de garantir une reprise à chaud sans perte de contexte en cas d'interruption, de timeout ou de changement d'agent :

- **Au début de chaque étape** (ex. ADR, protocole/store, port modèle, transport/sécurité, parité UI/CLI/TUI/Web, campagne E2E) : consigner immédiatement les travaux démarrés en statut **`EN COURS`** (étape, objectif, fichiers/crates ciblés, horodatage ISO-8601).
- **À la fin de chaque étape / jalon / test (avant de passer à l'étape suivante)** : basculer l'étape en **`DONE`** (ou **`BLOQUÉ`**), consigner la preuve réellement exécutée et marquer la nouvelle étape **`EN COURS`**.
- **En fin de session / passation** : consolider l'état final complet et vérifier que `git status` et l'inventaire des ressources actives reflètent la réalité exacte.

En cas d'écriture autorisée dans `/Volumes/personal_folder/ovtp-ops` (identité partagée du realm `unleash`), la même traçabilité est reportée dans `/Volumes/personal_folder/ovtp-ops/HANDOFF.md` conformément à la gouvernance partagée d'`ovtp-ops`.

## 2. Contenu obligatoire de `HANDOFF.md`

Tout `HANDOFF.md` mis à jour doit obligatoirement comporter les 5 sections suivantes :

1. **Identité d'exécution** :
   - Date et heure ISO-8601 avec fuseau horaire (ex. `2026-12-07T21:10:00+01:00`).
   - Projet, branche Git, SHA Git de départ, SHA Git final et état `git status` exact.
2. **Journal chronologique des actions** :
   - Chaque décision prise, chaque arbitrage technique et chaque fichier créé, modifié ou supprimé avec sa justification précise (y compris toute écriture dans `ovtp-ops`).
3. **Preuves vérifiées** :
   - Commandes exactes exécutées, statut réel (`PASS` / `FAIL` / `not_run`), et chemins des journaux ou artefacts de preuve.
   - **Interdiction absolue** de déclarer un test, un build ou une vérification au vert sans l'avoir réellement exécuté et lu sa sortie sur le SHA courant.
4. **État des tâches** :
   - **Terminées et prouvées** (avec SHA et preuve associée).
   - **En cours** (point exact d'avancement, fichier/ligne, prochain pas immédiat).
   - **Restantes / Bloquées** (cause précise, prérequis, arbitrage attendu de Louis).
5. **Ressources actives** :
   - Processus, sockets Unix, conteneurs, volumes, réseaux Docker, worktrees ouverts et ports TCP/UDP utilisés, avec mention explicite de ce qui a été nettoyé et de ce qui reste volontairement actif.

## 3. Sécurité & hygiène documentaire

- **Zéro secret (`INV-052`)** : ne jamais inscrire de mot de passe, clé API, `client_secret`, jeton OIDC, clé privée TLS ou contenu `.env` dans `HANDOFF.md`, les journaux ou les commits.
- **Zéro état runtime produit dans `.claude/` (`INV-046`)** : `HANDOFF.md` et `.claude/state/` sont des documents de gouvernance de développement, jamais lus ni écrits par les binaires Unleash à l'exécution.
- **Cohérence du dossier** : après toute modification de `.claude/rules/` ou `.claude/state/goals/`, exécuter `python3 tools/design-package/current_state.py .`, `python3 tools/design-package/regen.py .` et `python3 tools/design-package/validate.py .` (`0 errors`).
