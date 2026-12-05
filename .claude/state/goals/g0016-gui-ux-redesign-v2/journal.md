# Journal de la refonte V2

## 5 décembre 2026 — cadrage et réconciliation

ROOT (`01a2446b-0414-7f63-b55c-448b6f73ec23`) possède la branche d’audit. Les observations initiales des quatre dépôts et les empreintes des captures figurent dans `artifacts/gates/integrity-entry.json` et `artifacts/before/inventory.json` du rendu. Louis a autorisé l’exception de taille pour le worktree et les deux copies désignées. Les builds d’un audit antérieur restent dans leur périmètre d’origine.

La branche est partie de `443ed697`. La fusion locale `2409a457` conserve le deuxième parent `75bb1e0e`. Le rendu conjugue la localité déclarée et le résultat de la sonde, en séparant les observations positives. Le dossier régénéré signale zéro erreur au premier passage. La validation JSON Schema complète reste à exécuter avec son module disponible.

## Affectations

Tous les responsables ci-dessous sont enfants de ROOT dans la même session de développement. ROOT intègre les fichiers de la seule copie SSD du renderer et de la seule copie du banc Rust. Les périmètres et chemins sources sont disjoints. Les preuves appartiennent au dossier de rendu V2.

| Sous-agent | Résultat requis |
| --- | --- |
| /root/chat_backend | Tour conversationnel réel, mise en file, politique, modèle, résultat et provenance durables |
| /root/chat_ui | Conversation, historique, qualification et commandes du compositeur |
| /root/cli_tui | Parité des opérations chat et workspace, projection locale des profils TUI |
| /root/workflow_graph, /root/run_projection | Graphe engagé unique, étapes et itérations observées |
| /root/workflow_editor | Édition sans JSON courant, parcours intention et CSV |
| /root/hierarchy, /root/agent_binding | Trois niveaux, délégation, inspecteur et événements associés |
| /root/dashboard, /root/workspaces, /root/workspace_backend | TopBar et destination exacte, KPI, adoption explicite d’un espace et vues d’exploration |
| /root/settings_reports | Actions de modèle, sécurité, budgets, rapports et missions |
| /root/bundle_terminal | Mesure xterm et chargement différé |
| /root/contracts | Contrats fermés, exemples et validation de schéma |
| /root/browser_runtime, /root/local_model | Serveur de test isolé, vrai daemon et vrai pair Ollama, parcours et matrice de captures |

Les tests unitaires F-02 révèlent le rendu TUI en erreur avant correction. Pour l’attestation de localité, ROOT a imposé l’identité réelle du fournisseur. Un double de protocole identifié incorrectement a été arrêté avant toute requête de génération. Le reçu de ses compteurs est dans `artifacts/gates/model-fixture-stop.json`. La qualification positive doit passer par le véritable Ollama.
