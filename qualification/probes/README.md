# Sondes standalone sur binaires réels

`journey_probe.py` exécute le parcours passant par les opérations publiques : amorçage de développement, projet/mission, brouillon, validation, publication, runs, pause/reprise, annulation avant dispatch, rapport, export et lecture intégrale par `ReadArtifact`. Il attend les états réellement lus, conserve les reçus bruts et vérifie l'empreinte du contenu exporté.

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
