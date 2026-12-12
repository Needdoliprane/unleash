# Automatisations (`F019`), Agents & Terminaux PTY

## 1. Automatisations déterministes (`F019`)

Unleash sépare strictement **rejeu mécanique déterministe** (`replay`) et **supervision par blocs / conception bornée** (`supervised`) :

- En mode **`replay`**, les paramètres de template (`template.replay-rows`, `template.reconcile-csv`) sont compilés vers `unleash.workflow.v1.2` sous **`model_policy = forbidden`** : aucun appel LLM transitif n'est possible au runtime.
- Les données d'entrée CSV (`ImportAutomationData`) sont importées depuis un chemin relatif validé du projet (`project_file`) ou un transfert segmenté scellé par SHA-256 (`client_upload`). Les traversées `..`, `.claude/`, `.env*` et chemins absolus sont refusés fail-closed.
- La publication (`PublishAutomationVersion`) exige d'abord une validation statique (`ValidateAutomationDraft`) puis une évaluation qualifiée (`EvaluateAutomationDraft`) vérifiant schéma, bornes et révision des données.

### Déclenchement périodique & frontière Q-21 (V1)

En **V1 (`Q-21`)**, `unleashd` n'exécute **aucun ordonnanceur calendaire interne (`cron`)** : les runs ne démarrent jamais seuls en arrière-plan sans déclencheur explicite. Pour exécuter une automatisation publiée à heure fixe, branchez votre ordonnanceur OS (`crontab`, `systemd timer`, CI) sur la CLI non interactive `unleash` — voir [`examples/05-automation-and-schedules/run_scheduled_cli.sh`](../examples/05-automation-and-schedules/run_scheduled_cli.sh).

Lancer l'exemple complet :
```sh
make example-05-automation
```

## 2. Hiérarchie d'agents (`N+2` / `N+1` / `N`) & admission bornée

- **Séparation des responsabilités** :
  - **`N+2` (Orchestrateur racine)** : pilote la mission et la portée projet.
  - **`N+1` (Coordinateur)** : répartit les sous-tâches dans le périmètre délégué sans dépasser son contrat de rôle (`unleash.role.v1`).
  - **`N` (Exécutant spécialisé)** : accomplit une tâche bornée sans auto-élévation de droits.
- **Plafond global d'admission** : `5` places concurrentes par défaut (jusqu'à `50` au maximum), partagé entre invocations d'agents, workers de rejeu et sondes modèles — aucune sixième place cachée (`INV-012`).
- **Harness seul maître des transitions** : aucune étape agent ne modifie l'état durable en dehors des commandes IPC vérifiées par `unleashd`.

## 3. Terminaux supervisés (`unleash-process-host`) & garde-fous

- Tout terminal interactif (`PTY`) est isolé dans le binaire dédié `unleash-process-host`, supervisé avec jetons de contrôle issus du générateur aléatoire du système (`getrandom`), récupération propre après redémarrage et nettoyage sans processus zombies.
- La politique projet/globale (`SetPolicy` : `standard` ou `strict`) et AI-Guard (`ConfigureGuard`) vérifient chaque effet externe avant exécution ; un effet à issue inconnue bascule en réconciliation (`InspectRecovery`), jamais en succès silencieux ni retry aveugle.

## 4. Runtime navigateur (`unleash-browser`) & frontière d'image K8s

- Le daemon expose [`DaemonBrowserRuntime`](../crates/unleash-daemon/src/browser_runtime.rs) raccordant l'adaptateur WebDriver W3C `FantocciniBrowserAdapter` (`BrowserPort`) et le proxy d'egress loopback confiné `EgressProxy` (`EgressPolicy` fail-closed + anti-SSRF + `model_policy = forbidden`).
- Les binaires `Chrome for Testing` + `chromedriver` sont **opt-in côté poste hôte** (inventoriés passivement par `GetHealth` ; jamais téléchargés implicitement et absents par conception de l'image conteneur minimale `debian:13-slim` de Kubernetes).

Un échantillon CSV limité à l’en-tête représente zéro ligne. La qualification v1.2 évalue la garde sur ce lot vide, sans créer de ligne fictive. Une garde qui exige une ligne échoue.

L’empreinte de lot inclut la projection des résultats observés après chaque ligne. À entrées identiques, une sortie différente change cette empreinte. La clé de reprise du crochet reste liée aux entrées.

Le replay de qualification v1.2 vérifie les opérations atteintes avec la même règle que le driver. `demo.data.render` ne peut pas valider un rendu sans producteur.

Pour conserver les identifiants métier, indiquez `row_id_column` dans le schéma JSON de `schema_ref` dès l’import. La révision conserve ce schéma avec les données. La qualification et le rejeu relisent les mêmes identifiants. Réimportez les CSV dont le schéma n’avait pas été conservé.

Pour `demo.contract.reconciliation@1`, la préparation du run lie l’aperçu à l’empreinte de chaque fichier droit distinct. Gardez ces fichiers accessibles et inchangés jusqu’au calcul. Au premier envoi, une source absente produit `AUTOMATION_INPUT_INVALID` et un contenu modifié produit `STALE_EVIDENCE`. Aucun rapport n’est publié dans ces deux cas. Pour accepter une nouvelle version, préparez un nouveau run. Après confirmation, la reprise réutilise le rapport retenu.
