# Sondes standalone sur binaires réels

Ce répertoire regroupe les 9 scripts de sondes et de contrôles hors banc principal :

| Script | Rôle et portée | Prérequis |
| --- | --- | --- |
| `journey_probe.py` | Parcours public complet (`dev seed`, projet/mission, brouillon, validation, publication, runs, pause/reprise, annulation, rapport, export et `ReadArtifact`) avec option `--ollama-relay-url` vérifiant `model_calls_count=0` en `model_policy=forbidden`. | `UNLEASH_BIN_DIR`, `--results-dir` neuf |
| `ollama_request_counter.py` | Compteur HTTP de boucle locale privé utilisé par `journey_probe.py` et `reproduce_cancel_race.py` pour distinguer connexions TCP, requêtes HTTP et appels de génération. | Python stdlib (`http.server`) |
| `reproduce_cancel_race.py` | Reproducteur borné (max 5 essais) de course d'annulation après pause/reprise ; quitte avec le code 1 si une annulation dépasse 20 s. | `journey_probe.py`, `ollama_request_counter.py`, `UNLEASH_BIN_DIR` |
| `restart_paused_cancel.py` | Sonde de continuité sur API publiques : met en pause un replay en file, tue uniquement son `unleashd` par `SIGKILL` après contrôle `/proc`, redémarre sur le même store, annule et vérifie la capacité libérée sur le replay suivant. | `journey_probe.py`, `UNLEASH_BIN_DIR`, `--results-dir` |
| `project_concurrency.py` | Lance 16 commandes `CreateProject` concurrentes contre un `unleashd` privé pendant un pouls `GetDaemonStatus`, réconcilie reçus vs `BACKPRESSURE` et contrôle SQLite en lecture seule. | `--bin-dir`, `--sandbox-parent`, `--artifacts` neuf |
| `check_broker_evidence_scope.py` | Test `unittest` vérifiant la concordance stricte entre les classes `EffectsClass::*` exercées par le témoin de `EV-F017-002.json` et ses `clauses_verified`. | Arbre du dépôt |
| `check_standalone_dependencies.py` | Test `unittest` vérifiant via `cargo tree --locked --offline --all-features` que `unleash-aifm-bootstrap` reste absent des dépendances runtime de `unleash-daemon`, `unleash-client`, `unleash-tui` et `unleash-gui`. | `cargo` hors ligne |
| `check_terminal_fixture_teardown.py` | Test `unittest` Linux (`/proc` + `pidfd_open`) vérifiant que le témoin `track_b_a04_105_expired_renewal_approval_rejects_stale_and_disposes_pending_renewal` ne laisse aucun `unleash-process-host` actif après sortie. | Linux, `unleash-process-host` compilé (`CARGO_TARGET_DIR`) |
| `check_partner_decision_route.py` | Test `unittest` comparant sans requête réseau la route d'évaluation de `HttpGuardAdapter` aux routes natives du dépôt partenaire `AI_GUARD_REPOSITORY` (ignoré si non défini). | `AI_GUARD_REPOSITORY` (gate `EXT-GUARD`) |

## Règles communes aux sondes CLI (`journey_probe.py`, `restart_paused_cancel.py`, `reproduce_cancel_race.py`)

Les binaires existants `unleash` et `unleashd` sont sélectionnés par `UNLEASH_BIN_DIR`. `--results-dir /chemin/absolu/nouveau` désigne une exécution entière ; le chemin doit être absent. Une racine existante, même vide, est refusée avant écriture. Les fichiers de journal sont créés de façon exclusive. Le dossier contient `execution.json`, les sous-dossiers privés `data/`, `rdv/` et `logs/`, les commandes/payloads, stdout/stderr, codes de sortie, horodatages et `logs/summary.json`. Les empreintes des deux binaires sont enregistrées au démarrage.

L'option `--ollama-relay-url http://127.0.0.1:PORT` ajoute un compteur privé sur port éphémère devant un relais d'audit existant. `ollama_request_counter.py` doit être placé à côté de la sonde. Une connexion TCP sans HTTP vérifie la séparation des compteurs, puis un GET `/api/tags` prouve la transmission au serveur réel. Un profil `ollama/local_only/user_managed`, sans authentification, est enregistré sur ce compteur ; son document normalisé est attesté par le digest public et son reçu. Il reste `qualification=required` : la configuration ne remplace pas `TestProviderProfile`.

Pendant le nouveau replay `model_policy=forbidden` de trois actions locales intégrées, la sonde mesure séparément connexions TCP, requêtes HTTP et requêtes de génération reçues. Elle vérifie les trois actions `observed_success`, le run `succeeded` et un rapport public ciblant ce run avec `model_calls_count=0`. Ce dernier couvre les appels enregistrés et rattachés au run ; l'observation du compteur est indépendante. L'intervalle et les compteurs complets sont conservés dans `forbidden-counter-window.json` et `counter-final.json`. Le compteur ne mesure que le trafic passant par son endpoint ; les actions de démonstration ne qualifient aucun adaptateur métier externe.

`reproduce_cancel_race.py` est une commande distincte, qui utilise les mêmes options et dépend des deux fichiers précédents. Elle réalise au maximum cinq séquences nominales pause/reprise/annulation. Si une annulation reste non terminale vingt secondes, elle conserve cet échec et quitte avec le code 1. La course dépend de l'ordonnancement ; cinq passages réussis donnent le code 0 sans revendication de reproduction. Aucun correctif du produit ni injection de panne n'est appliqué.

| Code | Signification |
| --- | --- |
| 0 | Tous les contrôles exécutés ont réussi. |
| 1 | Un contrôle a échoué ou une exception a interrompu le parcours ; consulter les sorties brutes. |
| 2 | Arguments ou binaires invalides, ou racine d'exécution déjà existante. |

Employer un nouveau dossier à chaque essai. La sonde ne réinitialise pas une base existante. Elle arrête et récolte son daemon et son compteur ; le relais fourni par l'opérateur reste géré par celui-ci. Les scénarios sont synthétiques, sans `.env`, secret ou génération de modèle. Les compilations et exécutions restent soumises aux règles du banc Docker du dépôt.
