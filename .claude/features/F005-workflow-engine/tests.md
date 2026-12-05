# F005 — Tests et preuves attendues

| Test | AC | Injection ou jeu de données | Preuve attendue |
|---|---|---|---|
| T-F005-001 | AC-F005-001 | Publication v2 entre deux appels, deux steps et un crash. | EV-F005-001 : historique de digests immuables. |
| T-F005-002 | AC-F005-002 | Rejouer corpus ordonné dans deux processus sans I/O. | EV-F005-002 : états/intents canoniques identiques et trace zéro adaptateur. |
| T-F005-003 | AC-F005-003 | Tables de vérité 3 valeurs, types et scopes de lecture. | EV-F005-003 : choix exacts, blocages et diagnostics. |
| T-F005-004 | AC-F005-004 | Bornes 1/N, dernier budget disponible, dépassement, reprise. | EV-F005-004 : ledger cumulatif et refus de réservation. |
| T-F005-005 | AC-F005-005 | Permutations de trois branches, seuil atteint, effet inconnu. | EV-F005-005 : join, stop, fencing et clôture ordonnés. |
| T-F005-006 | AC-F005-006 | Crash après effet avant observation durable. | EV-F005-006 : incident, interrogation de résultat et absence de doublon automatique. |
| T-F005-007 | AC-F005-007 | Fixture merge-only, puis permission retirée. | EV-F005-007 : plan effectif sans audit/test et refus de sécurité séparé. |
| T-F005-008 | AC-F005-008 | Branche longue, v2 candidate, demande de nouveau run ; successeur refusé PREDECESSOR_NOT_TERMINAL puis accepté après état terminal ; second successeur refusé SUCCESSOR_EXISTS. | EV-F005-008 : frontière visible, choix v2 du successeur éligible. |
| T-F005-009 | AC-F005-009 | Coupures avant/après commit et notification outbox. | EV-F005-009 : récupération sans perte logique et déduplication. |
| T-F005-010 | AC-F005-010 | Course BindRole / activation du nœud par le reducer (NodeActivated) et tentative de reliaison. | EV-F005-010 : un ordre gagnant, manifest append-only et binding figé. |

Le harness de test doit explorer les entrelacements des commandes incompatibles et produire un journal minimal de reproduction. Les tests de propriété ciblent unicité d'activation, conservation des budgets et immutabilité du run ; ils ne répliquent pas simplement le code d'implémentation. Les tests de sécurité injectent acteur forgé, preuve hors scope et changement de rôle augmentant les capacités. Tous restent planifiés ; la validation documentaire des exemples JSON est un contrôle différent, insuffisant pour déclarer cette feature implémentée.

### Consultation paginée des runs engagés

Pour la lecture de T-F005-001, préparer deux runs dans un projet, dont un sur v1 alors que v2 est publiée. Garder un troisième run dans un autre projet. Via le socket avec `page_size=1`, vérifier l’ordre croissant, les deux identités sans doublon, le watermark et la fin de liste. Ouvrir le run v1 avec `GetRun` et comparer son identité, sa version engagée et les champs de résumé à état stable.

Vérifier aussi la page vide d’un projet autorisé, le refus d’un projet hors mandat, la reprise avec un curseur d’un autre projet, l’expiration après changement de lignée et l’absence de mutation. Faire le même choix de run depuis GUI et TUI pour PAR-WORKFLOWS-05. Les schémas contrôlent les bornes, les champs et les formes. Les tests produit restent requis pour la visibilité, l’ordre, la provenance du curseur et la lecture concurrente.

### Persistance d'une activation de tâche

Le sous-cas Store de T-F005-001/009 matérialise une tâche depuis un run de fixture avec définition épinglée et objet retenu. Il vérifie étape, tâche, reçu et événement, le rejeu, le refus d'une source rattachée à une autre version, les bornes du nœud ainsi que l'annulation atomique avant commit. L'exécution du reducer et l'admission réelle ont leurs propres preuves.

### Échec local d’entrée

Le sous-cas Store de T-F005-002 démarre un body racine `fail` sur une version épinglée. Contrôler un débit d’une activation, l’état `failed`, les horodatages de début et de fin identiques, les deux événements ordonnés et le diagnostic exact. Les tables de tâches, d’invocations et d’échéances du run doivent être vides. Après réouverture, relire l’état et le flux, puis rejouer la commande et comparer le reçu et les événements. Les profils v1.1 et v1.2 exercent aussi cette entrée sous `forbidden`, avec des plafonds d’effets nuls.

### Cas R6 pour T-F005-003/006

Le corpus inclut for_each v1.2 aux cardinalités 0,1,100,101,300,10 000 ; contrôle des bornes, portées et curseurs à chaque cutpoint. Un effet unknown en body ne fait pas avancer la ligne ; seule une route diagnostique effectivement atteignable peut agir sous blocage. Le ledger reste bloqué durant un choix et un avis continue non étayé. Les EV doivent montrer l’ordre de commits, les admissions réduites, la résolution puis seulement la continuation normale. Les versions v1/v1.1 conservent leurs fixtures et sémantique.

## Compléments V2 de T-F005-001

`t_f005_step_projection` confronte les étapes durables à la projection, leurs identités, états, révisions et vecteurs d'itération. Le parcours socket `support/run_steps.rs` vérifie le rattachement au run et au projet demandés aux transitions réelles. Couvrir page sans étape, borne de 1000 et couverture tronquée, branche, boucle, décision humaine, échec et observation terminale sans étape. Le test documentaire `test_gui_v2_contract.py` refuse états et champs inconnus, tentative nulle, vecteur invalide et couverture absente.

Le parcours mécanique V2 confronte le nœud réel `observe_0` au champ `definition_node_id` d'action, puis vérifie que l'élagage de la seule preuve d'événement retire ce champ en conservant l'action. Le test de contrat autorise son absence, refuse une coordonnée vide et conserve les étapes et actions comme identités distinctes.


### Régression V2 — sorties observées fermées (REQ-AUTO-015 / GetRun)

`tools/design-package/test_gui_v2_contract.py::test_run_observed_outputs_are_closed_and_preserve_exact_i128` valide la forme CSV complète avec écarts et montants exacts, les deux extrêmes i128 et zéro, la forme observation `{mutation_count:0}` et l’omission des sorties sans preuve. Refus : sortie `null`, champ supplémentaire à chaque niveau, rapport partiel, `report_complete:false`, mutation inventée, compteur négatif/hors JSON sûr, montant numérique/flottant/exponentiel, signe plus, zéro initial/négatif et débordements i128. Les formes sont liées à `demo.data.observe` / `demo.data.reconcile`, sans sortie générique permissive.

Rouge réellement observé avant correction : le nouveau test et l’enveloppe publique finale du run `a1c43aa3-003f-469e-95cc-672c83e5614e` étaient rejetés par `additionalProperties:false` pour `outputs`. Après correction, les 15 tests du fichier et les quatre enveloppes complètes de ce run dans `artifacts/after/workflow-editor-pass3/exchanges.json` sont valides. La quatrième (`calls[111].response.value`) contient le rapport réel : `report_complete:true`, `all_matched:false`, zéro mutation, une ligne gauche, deux droites et écarts conservés. Le récapitulatif de campagne est `journey-draft-csv.json` ; aucune copie de réponse ni résultat de test Rust n’est fabriqué par ce contrôle documentaire.

Le producteur doit garder ses tests de digest/CAS atomique, reprise après nouvelle époque/fence et disparition de source ; le test documentaire ne les remplace pas. Une preuve absente n’invente pas `mutation_count`, `safe_to_continue` ou `effect_state`, et une garde sans sortie retenue reste inconnue.


Oracle du nom public d’opération : quatre snapshots GetRun du run `811b5719-9c2a-4187-864a-6ab17ea98e3e` dans `artifacts/after/run-composed-34a-completion/result.json` valident le schéma avec `action_type:demo.data.observe`, sans `outputs` sur cette ancienne version servie. Le test de contrat accepte séparément la nouvelle forme `{mutation_count:0}` pour ce nom exact et refuse l’ancienne faute `demo.observe`, les noms render et une forme CSV attribuée à l’observation. Rouge de cette correction réellement observé avant modification du schéma, puis 15 tests verts et les quatre enveloppes CSV toujours valides. Une projection publique live de la nouvelle combinaison observation + sorties reste à produire après rebuild ; elle n’est pas déduite des snapshots 34a. Le delta actuel concerne le port replay durable `forbidden`, sans extension des ports supervisés.
