# Travaux en cours et à venir

Vue générée à partir des fiches `goal.md`. Les décisions et preuves sont conservées dans leurs journaux.

[Programme V1](goals/g0000-v1/goal.md) · 2/8 jalons clos

## Travaux en cours

### M2 — Bloqué

Exécutions, router modèles API/locaux & processus : F003, F011, F012

[Fiche](goals/g0003-m2/goal.md) · [Journal](goals/g0003-m2/journal.md)

Réévaluation réconciliée (`A06-007` + `revue-18.md`, [`qualification/m2/exit.md`](../../qualification/m2/exit.md)) : **`4 passed, 33 partial, 2 not_run, 0 failed`** (`F003` `2/9/0`, `F011` `2/6/2`, `F012` `0/18/0`). Le clôturé historique `e4b6c702` (`34/39 passed`) provenait de l'ancien décompte `gen_m2_evidence.py` ; le jalon repasse `blocked` jusqu'à fermeture des témoins internes et portes externes :

| Périmètre ouvert (`e39d2431`) | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| `EV-F011-007, 009` (`not_run`) & sous-clauses `EV-F003/F011/F012` `partial` | Compléter `EV-F003-001/003/006/007`, `EV-F011-001/004/006/008/010` (`discovery_trace`, arbre OS, E2E CSI/OSC, matrice GUI/stop/worktree) et `EV-F012-001/002/003/006/007` | Témoins internes restants + `EXT-OS` (`EV-F011-010` reboot) |
| Modèles réels & runner macOS (`EXT-MODEL*`, `EXT-OS`) | Qualification Q-19 `Ollama`/`LM Studio`/`llama.cpp` (`H1`/`H2`), essais live + `gpt-6.1-sol`/`claude-fable-5-2` (`EXT-MODEL`, incluant `EXT-LIVE` `R7-007`) et `Rust (macos-latest)` sur `e39d2431` | `EXT-MODEL-LOCAL`, `EXT-MODEL`, `EXT-OS` |

Historique consolidé de l'ancienne table M2 (travaux antérieurs jusqu'au 30 novembre 2026 ; conservé pour traçabilité) :

13 des 16 lots sont intégrés. Le transport, l’observation Store, la préparation Ollama et la lecture SQLite de l’autorisation durable sont intégrés. `c2d1107` rend l’attestation d’affectation obligatoire pour le classement partagé et le bail. Le réveil automatique F003, le raccord natif F012 et les critères de sortie du jalon restent ouverts. [Port SQLite](goals/g0003-m2/journal.md#validation-ciblée-du-port-authorizing) · [Admission commune](goals/g0003-m2/journal.md#admission-commune-intégrée)

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Schémas du protocole | Les requêtes et événements respectent le schéma du dossier. | Les deux filtres passent en Docker sur `4ac696c`. [Contrats locaux](goals/g0003-m2/journal.md#27-novembre--ordonnanceur-et-schémas-sur-la-composition-m2) Hors lignée courante au 29 novembre 2026 (ROOT) : `4ac696c` n'est pas ancêtre de `goal/g0003-m2` ; la preuve citée porte sur l'ancienne composition et reste à rejouer sur la pointe finale du jalon. |
| F003 · Ordonnancement | Exiger l’inventaire et ses références avant le bail après `AssignTask`. Préserver l’ordre des unités éligibles et laisser avancer une sonde devant une affectation sans preuve. | Intégré en `c2d1107`. Le rejeu renouvelle son observation après redémarrage. Le retrait d’un skill invalide l’éligibilité à jeton inchangé. Le classement commun laisse avancer une sonde devant une affectation sans preuve. Les 192 essais ciblés et les contrôles Rust du workspace passent. [Qualification](goals/g0003-m2/journal.md#admission-commune-intégrée) |
| F003 · Réveil du worker | Préparer les comptes durables du candidat exact puis déclencher le tour depuis le daemon, y compris après redémarrage et libération d’une place. | ROOT. Deux essais avec le binaire empaqueté qualifient un tour explicite, la prise unique et l’engagement avant activation. L’observation que produit `AssignTask` reste le point de raccord du réveil automatique. [Qualification](goals/g0003-m2/journal.md#admission-commune-intégrée) — Note du 30 novembre 2026 (ROOT) : Tranche remise le 30 novembre (`task/g0003-m2/f003-wakeup@b9b3325b` : bibliothèque, raccord `unleashd`, témoin e2e rouge puis vert) ; revues indépendantes en cours, puis intégration. — Note du 30 novembre 2026, 01:25 UTC (ROOT) : Revues rendues (Standards ; Spécification et avocat du diable) : « intégrer sous conditions ». Douze conditions envoyées à l'auteur : journal du worker voisin absent, garde du voisin non exécutable, requête SQL descendue dans le Store, port d'essai en `pub(crate)`, attentes bornées, rouges par retrait rejoués sur la tête, dossier F003. Le jalon (`3dae4291`) est à fusionner d'abord. |
| F012 · Préparation | L’empreinte figée doit correspondre à la décision admise et à l’identité du pair observé. | Port et permis partagé sur `compose-dev@ea15d38`, 12 cas daemon et 21 cas de placement Store, Rustfmt et Clippy strict réussis dans Docker. Le runner Darwin et le passage au jalon canonique restent ouverts. [Preuves](goals/g0003-m2/journal.md#28-novembre--reprise-des-validations-f012-et-f003) Hors lignée courante au 29 novembre 2026 (ROOT) : `ea15d38` vit sur `task/g0003-m2/compose-dev` (ancienne composition), non porté sur le jalon ; report à planifier (tranche F012). |
| F003 · Gate du témoin | Conserver les scénarios d’affectation et de préférences avec Clippy strict. | Intégré dans `23621b4`, arbre de `97c762a`. Quatre tests existants, Rustfmt du daemon et Clippy `--lib --tests` réussissent dans Docker. Le WIP local est réappliqué. La campagne du workspace porte la composition finale. [Contrôles](goals/g0003-m2/journal.md#intégration-du-contrôle-clippy-m2) |
| F002 · Schéma courant SQLite | Créer le catalogue du jalon depuis une base vide, rouvrir le même catalogue et refuser un catalogue divergent sans le modifier. | Intégré sur le jalon local `d128dbc` après revue indépendante. Le catalogue courant est créé directement. Les 30 tests d’ouverture, sauvegarde et restauration passent sur ce SHA, avec Rustfmt et Clippy strict du Store. Les 200 essais de `8b48fdb` qualifient le port précédent. L’ADR-23 est propagé dans le dossier de travail, validé à zéro erreur. [Décision V1](goals/g0000-v1/goal.md#schémas-de-développement-avant-la-v1-publiable) · [Port et preuves](goals/g0003-m2/journal.md#premier-témoin-du-schéma-courant-f002) |
| F012 · Politiques de modèle | Publier et révoquer dans une portée autorisée, conserver les versions et le reçu après redémarrage. | Intégré en `9ecf3e5` sur le catalogue courant. Les 57 tests ciblés, Rustfmt, Clippy et rustdoc passent dans Docker. Un refus de politique annule aussi la préférence de skill de la même commande et ne produit aucun reçu. [Intégration](goals/g0003-m2/journal.md#publication-et-révocation-de-politique-intégrées) |
| F003 · Affectation | Sur le socket, `AssignTask` applique la politique publiée et exclut une invocation de l’admission après révocation de sa version épinglée (REQ-MODEL-002). | Intégré en `d4ee63b`. Huit cas daemon couvrent notamment bundle préparé, mise en file, révocation, profil épinglé et rejeu. La campagne de 132 réussites couvre aussi l’isolation d’un bundle illisible. Les preuves d’effets et du worker relèvent de l’ordonnancement. [Intégration](goals/g0003-m2/journal.md#consommateur-de-politique-f003-intégré) |
| F005 · Skill d’entrée | `StartRun` lit `skill.contract` du document R7 et engage le profil unique épinglé au rôle. | Intégré en `149dec6`, arbre qualifié de `4184cd6`. Le socket active la tâche, engage l’affectation et rejoue son reçu après redémarrage. Le lecteur refuse les formes hors schéma. Les 184 cas ciblés, Rustfmt, Clippy et rustdoc du workspace passent. [Intégration](goals/g0003-m2/journal.md#contrat-du-skill-r7-et-dépendances-intégrés) |
| F012 · Modèle interdit | `StartRun` d’un run à entrée agente sous `model_policy=forbidden` est refusé avant tout effet avec `CapabilityDenied` et `ModelCallsForbidden` (REQ-MODEL-018). | Le garde de la définition engagée est porté dans `d4ee63b`, avec trois contrôles unitaires de politique. Le refus IPC ciblé garde sa preuve historique sur `209ff08`. La qualification complète du parcours agent et le démarrage sans agent dans M3 restent ouverts. [Port M2](goals/g0003-m2/journal.md#consommateur-de-politique-f003-intégré) Hors lignée courante au 29 novembre 2026 (ROOT) : la preuve IPC citée sur `209ff08` vit sur une branche latérale ; seul le garde unitaire de `d4ee63b` est sur le jalon, la qualification IPC reste à faire. |
| F012 · Génération managée | Le parcours de génération via un service fournisseur managé va du placement à l’observation du résultat, sur le socket (REQ-MODEL-015, REQ-MODEL-013). | Les deux témoins de classement mixte passent sur `c2d1107`, avec le même filtre que le tour d’invocation. La borne d’échéance privée reste conservatrice. Le raccord natif au pair et la reprise d’un placement gardent leurs preuves de sortie. [Admission commune](goals/g0003-m2/journal.md#admission-commune-intégrée) |
| F012 · Transport Ollama | Borne de connexion et budget de génération distincts. Une autorisation expirée pendant la génération laisse l’issue inconnue. | Intégré sur le jalon `e9266ff`. Les 94 tests routeur et quatre tests protocole passent dans Docker avec formatage et Clippy strict. Le probe managé depuis le daemon et le pair natif restent à qualifier séparément. [Port intégré](goals/g0003-m2/journal.md#28-novembre--port-du-transport-ollama-intégré) |
| F012 · Inventaire | Les trois tests `t_f012_013_inventory_*` passent sur l’arbre composé. | ROOT. Les trois cas IPC et le cas ciblé du Store passent dans Docker sur le catalogue courant de `8b48fdb`. [Port et preuves](goals/g0003-m2/journal.md#premier-témoin-du-schéma-courant-f002) — Note du 30 novembre 2026 (ROOT) : Rejoué vert dans la campagne du jalon (`ee35080c`, puis `f9910a44` : 954 réussites, 0 échec). |
| F012 · Identité du profil de sonde | Exiger l’UUID du profil et les contrôles de mandat, de manifeste et de placement pour chaque sonde de génération. | ROOT. L’audit exact retrouve deux exceptions pour les anciennes fixtures. Le producteur opérationnel résout déjà le profil UUID. Adapter les fixtures à la préparation courante et conserver les cas de classement mixte et de budget. [Audit](goals/g0003-m2/journal.md#identité-du-profil-de-sonde-avant-v1) — Note du 30 novembre 2026 (ROOT) : Intégré au jalon (`7f0c6fce`) et publié sur `dev@f1bff3f5` (30 novembre) : `35b51eb9` exige le profil UUID canonique, le mandat, le manifeste et le placement pour toute sonde ; `t_f012_probe_preparation` vert ; tarif figé, égalité des comptes, rollback, coût nul, refus au-delà de la limite et plafond 5/50 (51e place refusée) par propriété, rouges puis verts. |
| F012 · Placement distant approuvé | Une sonde de génération distante et tarifiée est placée (placement `approved_remote`), puis admise avec réservation de son budget, de bout en bout (REQ-MODEL-015, REQ-MODEL-006). | ROOT. Lacune de développement du jalon, établie le 29 novembre par les revues de la tranche « identité du profil de sonde, budgets et plafond » : `PlacementMethod` ne connaît que `ManagedProcessNoEgress` ; une sonde distante tarifiée se prépare mais n'est jamais placée. Exigences : `.claude/features/F012-model-api-router/technical-design.md:103`, `interfaces.md:80`. Tranche à ouvrir. — Note du 30 novembre 2026 (ROOT) : Tranche ouverte le 30 novembre (`task/g0003-m2/remote-placement`, depuis `f9910a44`). |
| F012 · Sorties des fournisseurs | Engager le résultat sur le profil exact et libérer la place après un refus définitif établi. Conserver la place tant que l’issue reste inconnue. | Intégré sur le jalon `b5630b96` après revue indépendante. Les 22 cas ciblés, Rustfmt et Clippy strict passent sur ce SHA dans Docker. Les 150 cas de `1841a63` qualifient le routeur et les ports Store repris sans changement. Le socket Darwin reste ouvert. [Composition et preuves](goals/g0003-m2/journal.md#composition-du-consommateur-f012-avec-le-wip-m2) |
| F011 · Terminal | Capturer les identités et réservations du témoin F011-003, puis qualifier les cas applicables du banc `e2e_m2_terminal_recovery` qui compte 50 cas. | ROOT. `task/g0003-m2/f011-evidence@6eb7083` instrumente le vrai daemon et a passé les deux contre-revues statiques. Compiler et exécuter le filtre exact après prévol Docker. Le test F011-005 doit réunir la mort réelle de l’hôte et les états SQLite. Son tour d’implémentation est arrêté sur une demande d’authentification matérielle. Les causes des délais précédents restent ouvertes. Respecter la suspension du scénario CLI/PTY désigné. [Recette](goals/g0003-m2/journal.md#26-novembre--capture-de-la-reprise-f011-003) · [Arrêt du tour F011-005](goals/g0003-m2/journal.md#26-novembre--arrêt-du-tour-délégué-f011-005) · [Essais historiques](goals/g0003-m2/journal.md#26-novembre--première-divergence-des-reprises-f011) Hors lignée courante au 29 novembre 2026 (ROOT) : `6eb7083` (branche `f011-evidence`) n'est pas sur le jalon ; le banc compte 49 cas sur la lignée courante ; report prévu par la tranche F011-B. |
| REQ-SEC-007 | Une politique standard validée ne refuse plus la sauvegarde ni les opérations de terminal. | ROOT. Sauvegarde corrigée sur `78c33be`. Remise terminal de GLM `343d364` incluse dans `bd4df2897`. Le fichier entier rend 40 réussites et 14 ignorés. La sélection du même passage rend six échecs sur délai. Les preuves de la composition restent ouvertes. NON ACQUIS sur la lignée courante au 29 novembre 2026 (ROOT) : `78c33be`, `343d364` et `bd4df2897` vivent sur l'ancienne composition (`secfix-review`, `secfix`, `compose-dev`) ; le défaut est présent dans `backup_service.rs`, `terminal_service.rs` et `terminal_input.rs` ; report en cours (tranche SEC-007-P). — Note du 30 novembre 2026 (ROOT) : Port sur la lignée courante en finition (`task/g0003-m2/secfix-port`) : sauvegarde, lancement et saisie de terminal liés à la politique engagée ; deux revues « intégrer sous conditions » (dossier, gardes du magasin, garde de redispatch, mutation), conditions en cours de traitement. — Note du 30 novembre 2026, 01:25 UTC (ROOT) : Intégré au jalon (`goal/g0003-m2@3dae4291`, port de `task/g0003-m2/secfix-port`) et fusionné dans la lignée intégrée (`eaeb05fb`) : les trois courtiers sont liés à la politique engagée par la demande, l'allocation ou l'intention ; témoins nommés d'après T-F017-013. Gates de ROOT vertes sur le SHA exact (973 réussites, 0 échec). Limite : la mutation de ces deux gardes ne rougit pas (arrêt du démon avant le refus du terminal). |
| F002 · Motif de sauvegarde | Le schéma courant accepte le motif fermé utilisé par le code de sauvegarde. | `d128dbc` vérifie les trois motifs consommés par M2 dans la campagne F018. Les deux motifs supplémentaires attendent leurs producteurs et consommateurs. [Qualification](goals/g0003-m2/journal.md#premier-témoin-du-schéma-courant-f002) |
| Secret de contrôle et aléa de l'hôte | Les secrets de contrôle ne dérivent plus du générateur d'identifiants et l’aléa indisponible reçoit un refus net avant tout envoi à l’hôte (REQ-TERM-003). | ROOT. Le rouge isolé `Revision(2)` au lieu de `Revision(1)` est sur `82f87db8`. Sur `c790e83`, le tirage précède le permis et la relecture expire avant assertion. Après coordination et prévol Docker, isoler l’essai de refus avec la source d’aléa injectée sur `c790e83`. L’autre délai S2 garde sa qualification propre. [Recette et sorties](goals/g0003-m2/journal.md#26-novembre--première-divergence-des-reprises-f011) NON ACQUIS sur la lignée courante au 29 novembre 2026 (ROOT) : `82f87db8` et `c790e83` sont sur `task/g0003-m2/secfix` ; le secret de contrôle dérive encore du générateur d'identifiants dans `terminal_service.rs` ; report en cours (tranche TERM-003-P). — Note du 30 novembre 2026 (ROOT) : Port sur la lignée courante en finition (`task/g0003-m2/secfix-port`) : secret par `getrandom` avant le permis, `RandomSourceUnavailable` sans repli ; mêmes revues et conditions que REQ-SEC-007. — Note du 30 novembre 2026, 01:25 UTC (ROOT) : Intégré au jalon (`goal/g0003-m2@3dae4291`) et fusionné (`eaeb05fb`) : secret tiré de l'aléa du système (`getrandom`) avant le permis à usage unique ; `RandomSourceUnavailable` sans repli (`t_f011_003` et témoins du dossier F011). Même limite de mutation que REQ-SEC-007. |
| Dépendances | `cargo deny check` rend le code 0 avec les dépendances du candidat. | La mise à jour de `url`, de `cookie` et la règle `a176e7a` sont intégrées en `149dec6`. Cargo Deny 0.22.1 `--frozen check` rend 0 sur l’arbre exact avec RustSec `b9b8a3c2`. L’exception `cookie` 0.16.2 reste bornée au 28 février 2027. [Qualification](goals/g0003-m2/journal.md#contrat-du-skill-r7-et-dépendances-intégrés) Hors lignée courante au 29 novembre 2026 (ROOT) : `a176e7a` est la pointe de `task/g0003-m2/dependency-advisories` ; le correctif de même sujet figure sur le jalon en `4184cd6d` et `f7ffb321`. |
| Répertoire de rendez-vous | Sous Linux, un seul candidat `/run/user/<uid>/unleash`, refus explicite avant toute création si la racine runtime manque (REQ-CORE-001). | ROOT. `2130585` inclus dans le candidat, essai Linux à 0. La remédiation et la qualification macOS restent ouvertes. NON ACQUIS sur la lignée courante au 29 novembre 2026 (ROOT) : `2130585` est sur `task/g0003-m2/rendezvous-linux` ; `crates/unleash-platform/src/paths.rs` garde le repli `/tmp` sous Linux ; report en cours (tranche CORE-001-P). — Note du 30 novembre 2026 (ROOT) : Intégré au jalon (`ee35080c`, `8b8ac851`) et publié sur `dev@f1bff3f5` : sous Linux un seul candidat `/run/user/<uid>/unleash`, `failed_start` avec chemin et remédiation avant toute création ; témoins indépendants de l'hôte ; témoin macOS du démarrage par défaut exécuté par l'étape `fixture` de la CI (exécution `46329224785`, 22 tests exécutés sur `macos-latest`). |
| Q-19 | Les trois moteurs et les deux modèles produisent chacun les preuves des tuples de la matrice. | ROOT. Inchangé : manifeste Ollama A retrouvé, sonde de reprise `f905e524` relue. Les essais macOS et le lancement llama.cpp attendent leur autorisation normale. Hors lignée courante au 29 novembre 2026 (ROOT) : `f905e524` ne désigne aucun objet du dépôt ; identifiant non établi. |
| Composition M2 | Réunir les ports qualifiés, exécuter les gates complètes sur l’arbre final, intégrer sur `dev`, puis réconcilier M3 et M4. | Ports intégrés sur le schéma courant jusqu’à `149dec6`. Clippy et rustdoc passent sur le workspace entier. L’observation d’admission F003, la génération native F012, la qualification terminal autorisée et la campagne finale suivent. [Intégration](goals/g0003-m2/journal.md#contrat-du-skill-r7-et-dépendances-intégrés) — Note du 30 novembre 2026 (ROOT) : Trois tranches du jalon publiées sur `dev@f1bff3f5` (30 novembre 00:29 UTC) : CI 5/5 (exécution `46329224785`), étape `fixture` verte sur macOS et Linux. Restent : réveil F003 (remise), REQ-SEC-007/REQ-TERM-003 (finition), placement distant approuvé (ouvert), F011-B, Q-19, rapport de sortie. |
| Outillage Docker | Exécuter les validations sur le banc commun par SHA et retirer les ressources en fin d’usage. | `82f25b7` intègre le banc. `496fe4f` précise le réemploi du renderer à entrées identiques. `0048cce` fixe la recette hors ligne des arbres contenant SQLx dans le volume commun. ROOT a vérifié le réemploi des renderers sur les contrôles de M2 et sur la composition de M3 et M4. [Recette](../../tools/bench/README.md) · [Adoption](goals/g0003-m2/journal.md#validation-ciblée-du-port-authorizing) — Note du 30 novembre 2026 (ROOT) : `bench.sh` : profil de campagne sur le volume commun et garde d'espace libre (RETEX-012) ; `gates.sh` : étape `fixture` (tests à binaires de fixture) ; `reconcile-orphan.sh` suivi ; kit déployé et qualifié par exécution. |
| Ressources héritées | Retirer les ressources intégrées après vérification de leurs derniers consommateurs. | 17 worktrees et 66 branches locales après retrait de la branche du témoin d’admission, le quatrième retrait ciblé. Les trois bancs retirés avec leurs volumes privés rendent 896 828 Kio dans la VM Docker. Les deux checkouts M3 intégrés attendent la lecture privilégiée des ouvertures SMB. [Dernier retrait](goals/g0000-v1/journal.md#réconciliation-du-banc-f012a-arrêté) · [Contrôle SMB](goals/g0000-v1/journal.md#ouvertures-smb-des-deux-worktrees-intégrés) |

### M3 — Bloqué

Workflows, contrats, compétences, hiérarchie & automatisations : F005, F008, F006, F007, F004, F019

[Fiche](goals/g0004-m3/goal.md) · [Journal](goals/g0004-m3/journal.md)

Socle technique intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` avec banc Docker vert (`1 893` campagne + `46` `--ignored` + `103` Vitest GUI). Preuves réconciliées [`qualification/m3/exit.md`](../../qualification/m3/exit.md) : **`1 passed, 41 partial, 6 not_run, 0 failed`** (`F005` `0/9/1`, `F006` `1/8/1`, `F007` `0/14/4`, `F008` `0/10/0`) ; `F004` (`0/10/2`) et `F019` (`0/18/0`) suivies dans [M5](goals/g0006-m5/goal.md).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F005..F008` `not_run`/`partial` (`6` + `41`) | Tests dédiés pour `EV-F005-007`, `EV-F006-005` (`BoundOverflow`), `EV-F007-004/007/011/015`, `ReadArtifact` `workflow_draft_revision` (`EV-F006-010`, `A06-213`), déterminisme deux processus `EV-F005-002`, corpus `for_each` R6, matrice `T-F007-016` et cas négatifs `F006`/`F008` | À compléter avant clôture V1 |
| MySQL distant, macOS & E2E `B, I, J, K` | `t_f002_mysql_*` (`EXT-MYSQL`), `Rust (macos-latest)` sur `e39d2431` et scénarios complets modèles réels | `EXT-MYSQL`, `EXT-OS`, `EXT-MODEL`, `EXT-MODEL-LOCAL` |

### M4 — Bloqué

Travail réel dans les repositories : F010, F009, enrichissement F016

[Fiche](goals/g0005-m4/goal.md) · [Journal](goals/g0005-m4/journal.md)

Socle F009/F010 intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` et vert dans le banc Docker. Preuves réconciliées [`qualification/m4/exit.md`](../../qualification/m4/exit.md) : **`0 passed, 16 partial, 8 not_run, 0 failed`** (`F009` `0/9/3`, `F010` `0/7/5`) avec ajouts Piste A (`t_a01_203_reconcile_outcome_unknown_integration_*`, `t_a01_203_cas_pre_update_race_*`).

| Périmètre ouvert | Prochain résultat observable | Blocage / Dépendance |
| --- | --- | --- |
| Témoins `EV-F009/F010` `not_run` (`8/24`) & sous-clauses `R7-003/004` | Tests dédiés pour `F009-006/007/012`, `F010-002/005/007/008/010`, algorithme temporel `T-F009-005` et déplacement de branches `T-F010-004` | Campagne nominative restante |
| Scénarios polyglottes `A, C..G, L` & FS | Réconciliation crash FS `ext4`, conflits sémantiques multi-dépôts et agents réels | `EXT-OS`, `EXT-MODEL` |

### M5 — Bloqué

Expérience complète & connecteurs : F013, F014 (10 espaces), F015 (10 espaces), F016, parcours guidé Q-20

[Fiche](goals/g0006-m5/goal.md) · [Journal](goals/g0006-m5/journal.md)

Socle complet M5 intégré sur `e39d2431d29cef6ea9af8c72117d8875360a1044` (**`0 passed, 85 partial, 2 not_run, 0 failed`** dans [`qualification/m5/exit.md`](../../qualification/m5/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EXT-DOC` (F013) | Bloqué externe | Enregistrement `ovpt_official` Google Drive / OneDrive (ou repli `bring_your_own` Q-08) et comptes/jetons réels Drive, OneDrive, Notion (Q-09). |
| `EXT-BROWSER` (F019 / Q-18) | Bloqué externe | Couple épinglé `Chrome for Testing` + `chromedriver` du même build sur macOS `arm64` et Ubuntu `x86_64`. |
| `EXT-OS` & UX `Q-20` (`GATE-GUIDED`) | Bloqué externe | Parité gestuelle WebView OS native + vrai PTY, `VoiceOver`/`Orca`, dialogue natif GUI (`secret_bridge`), et `5` sessions GUI + `3` TUI non-développeurs + validation Louis. |
| Témoins internes `F004/F015/F019` | Ouvert interne | `EV-F004-009,010` (`not_run`) + sous-clauses internes `EV-F015-002/008` (`R7-005`/`A06-117`), `EV-F019-001/003/004/005/013/015` (`R7-013`/`A06-108/206/209/309/310`). |

### M6 — Bloqué

Sécurité, isolation `strict` Q-05 et adaptateur AI-Guard F017

[Fiche](goals/g0007-m6/goal.md) · [Journal](goals/g0007-m6/journal.md)

Socle F017/F018 intégré et réconcilié selon `revue-18.md` (**`0 passed, 19 partial, 3 not_run, 0 failed`** dans [`qualification/m6/exit.md`](../../qualification/m6/exit.md)). Restent ouverts :

| Porte / Périmètre | État | Prochaine action attendue |
| --- | --- | --- |
| `EV-F018-006` (`AccountingMismatch`, `R7-006`) | Ouvert interne | Rédiger et exécuter localement la réconciliation `AccountingMismatch` (multi-fournisseurs/coûts divergents, sans dépendance `EXT-OS` ni `EXT-DIST`) + compléments `EV-F017-004/006/007` & `EV-F018-001/002/007/009`. |
| `EXT-LINUX-ISOLATION` (F017 `bwrap`/`seccomp`) | Bloqué infra Linux | Exécuter réellement `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux autorisant les user namespaces (câblage déjà vérifié en banc par `W3A`). |
| `EXT-GUARD` (F017 `EV-F017-007..012`) | Bloqué externe | Connecter `HttpGuardAdapter` à un endpoint AI-Guard réel OVPT (contrat/TLS/révocation/cohérence cache/pannes). |
| `EXT-OS` (`F017`/`F018` `EV-F018-002,003,008`) | Bloqué externe | Dialogue natif GUI (`secret_bridge`), trousseau OS déverrouillé, `Rust (macos-latest)` Seatbelt sur `e39d2431`, `launchd`/`systemd --user` au logout, `C12` inter-boot et hibernation OS `EV-F018-003,008`. |

### M7 — Bloqué

Recette A–Z, F018 pannes/restauration, `unleash-update`, packaging macOS/Ubuntu, SBOM, OSS

[Fiche](goals/g0008-m7/goal.md) · [Journal](goals/g0008-m7/journal.md)

Socle V1 complété par `g0012-release-cicd` (`.github/workflows/release.yml` + `tools/release_bundle.py`) et [`g0013-v1-closure`](goals/g0013-v1-closure/goal.md) ; bilan consolidé des `240` preuves (`11 passed, 208 partial, 21 not_run, 0 failed`) dans [`qualification/m7/exit.md`](../../qualification/m7/exit.md#séparation-explicite-des-restes-à-faire-avant-release-v1).

| Porte externe / Suite ouverte | Statut | Pièces attendues de Louis / OVPT |
| --- | --- | --- |
| `EXT-DIST` & `EXT-OSS` | Bloqué externe | Developer ID OVPT, Hardened Runtime + notarisation DMG, Authenticode Windows, `.deb` Ubuntu, ancres compile-time `UNLEASH_RELEASE_MANIFEST_URL` / `UNLEASH_RELEASE_PUBLIC_KEY_HEX`, antériorité marque, contact sécurité, `EXT_OSS_ATTESTED`, SBOM/notices par binaire, inventaire session (`EV-F001-008`). |
| `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS` | Bloqué infra / CI | Exécution userns AppArmor Ubuntu nu (`bwrap+seccomp`), serveur MySQL 8.4 TLS (`23` tests `t_f002_mysql_*`), dialogue natif GUI (`secret_bridge`), matrice `macOS 15–27` & `Ubuntu 24.04/26.04` (`launchd`/`systemd --user`, inter-boot `C12`/`EV-F011-010`, `VoiceOver`/`Orca`, `ext4`, `A–O/W–Z`), relance CI `Rust (macos-latest)`. |
| `EXT-GUARD`, `EXT-DOC`, `EXT-BROWSER`, `EXT-MODEL` *(incl. `EXT-LIVE`)*, `EXT-MODEL-LOCAL`, `GATE-GUIDED` | Bloqué externe / Humain | Endpoint AI-Guard réel, clients/comptes OAuth, `chromedriver` appairé, clés live Haiku/Luna (`EXT-LIVE` -> `EXT-MODEL`) & `gpt-6.1-sol`/`claude-fable-5-2`, poids locaux `H1`/`H2`, `5` sessions GUI + `3` TUI non-développeurs `Q-20` + validation esthétique de Louis. |

### g0011-v1-qualif — Qualification V1 croisée : remédiation A–E, CI SHA-40, supply-chain et réconciliation honnête des 240 EV — En cours

[Fiche](goals/g0011-v1-qualif/goal.md) · [Journal](goals/g0011-v1-qualif/journal.md)

Pistes A–F vérifiées sur `goal/g0011-v1-qualif/integration` (`e39d2431` pour le code + commit Track F pour gouvernance/supply-chain/`EV-*`). Reste avant clôture du goal `g0011-v1-qualif` :

| Étape | État | Action attendue |
| --- | --- | --- |
| Intégration `dev` & CI GitHub Actions | En attente | Vérification finale par ROOT, fusion `goal/g0011-v1-qualif/integration` -> `dev`, push `origin/dev`, observation verte des `5` jobs CI (dont `Rust (macos-latest)` et `cargo-deny`) et nettoyage des worktrees `g0011-*`. |

### g0027-dockerhub-harbor-pipeline — Dépôt Docker Hub public (`ovpt/unleash`), pipeline `linux/amd64` Harbor DEV → Docker Hub QA & CI/CD — Bloqué

[Fiche](goals/g0027-dockerhub-harbor-pipeline/goal.md) · [Journal](goals/g0027-dockerhub-harbor-pipeline/journal.md)

| Périmètre | Prochain résultat observable | Statut |
| --- | --- | --- |
| Phase 1a — Audit & durcissement `.dockerignore` / `deploy/k8s/Dockerfile` | Zéro `.env`/`.state/`/`.claude/`/clé dans le contexte et l'image runtime ; cross-compile `$BUILDPLATFORM`, assets statiques `0644`, labels OCI | DONE |
| Phase 1b — Création dépôt public `docker.io/ovpt/unleash` (`is_private: false`) | **Action Louis** : créer l'organisation `ovpt` (`https://hub.docker.com/orgs/new`) puis le dépôt public `ovpt/unleash` (`https://hub.docker.com/orgs/ovpt/repositories`) — `POST /v2/repositories/` a renvoyé `HTTP 400 failed to retrieve the organization userOrOrgName : ovpt` (`GET /v2/user/orgs/` = `['dolicorp']`, re-vérifié en revue indépendante) | BLOQUÉ |
| Phase 2a — Build `linux/amd64` & push Harbor DEV | `registry.k8s.home.arpa/dev/unleash:sha-3f39cfa3@sha256:19d3d78c4d9d37de7afda60098452a2d7a66e7852cf0ad1e99125ef5ab675eca` (post-`g0026`) vérifié `linux/amd64`, `uid=1000`, assets `0644` (zéro exécutable dans `dist/`), `unleash 1.0.0`/`unleashd 1.0.0`, zéro fuite | DONE |
| Phase 2b — Push Docker Hub public `docker.io/ovpt/unleash` & pull anonyme | Promouvoir le digest exact `sha256:19d3d78c…` via `docker buildx imagetools create -t docker.io/ovpt/unleash:sha-3f39cfa3 registry.k8s.home.arpa/dev/unleash:sha-3f39cfa3@sha256:19d3d78c…`, vérifier `is_private: false` + manifest anonyme `linux/amd64`, puis appliquer QA (`kubectl --context qa apply -k deploy/k8s/overlays/qa` + `verify_k8s_unleash.py --env qa --compare-dev`) | BLOQUÉ |
| Phase 3 — Extension `.github/workflows/container-image.yml` + `deploy/k8s/README.md` | Double publication GHCR + Docker Hub conditionnelle (warning secrets partiels, garde `pull_request`, validation stricte grammaire OCI tags & `sha256:` digest, `.claude/schemas/skill.schema.json` dans `push.paths`), labels OCI, `$GITHUB_STEP_SUMMARY`, doc 2 registres (26 assertions bash/YAML PASS + run CI `48404452754` SUCCESS) | DONE |
| Phase 4 — Alignement `deploy/k8s/overlays/{dev,qa}` & qualification DEV + dry-run QA | DEV déployé depuis Harbor post-`g0026` (`pod/unleash-7dd9f6687d-zvl6w`, logs `unleashd` UTC ISO-8601 `F-FUNC-04b` vérifiés zéro-secret, `verify_k8s_unleash.py --env dev` **10/10 PASS**) ; QA `--dry-run=server` **PASS** (et rejet `:latest` confirmé par `qa-immutable-images`) ; pod QA live préservé sain | DONE (rollout live QA en attente Phase 2b) |

### g0030-dolicorp-dockerhub-qa — CI/CD & Push vers Docker Hub public `docker.io/dolicorp/unleash` (SBOM/SLSA, Docker Scout & Bascule K8s DEV/QA) — En cours

[Fiche](goals/g0030-dolicorp-dockerhub-qa/goal.md) · [Journal](goals/g0030-dolicorp-dockerhub-qa/journal.md)

| Périmètre | Prochain résultat observable | Dépendance immédiate et responsable |
| --- | --- | --- |
| Phase 1 — CI/CD `dolicorp/unleash`, README, tests | Workflow/doc/tests verts et poussés sur `origin/dev` pour déclencher `container-image.yml` | Édition + validations Phase 1 dans `.claude/worktrees/g0030-dolicorp-dockerhub-qa` |
| Phase 2 — CI réelle, lecture anonyme, Docker Scout & miroir Harbor DEV | Digest immuable `sha-<short>@sha256:...` vérifié sur Docker Hub et miroité bit-à-bit sur Harbor DEV | Run CI déclenché par Phase 1 |
| Phase 3 — Déploiement DEV & QA + E2E + clôture | `verify_k8s_unleash.py --env dev` (10/10) et `--env qa --compare-dev` (11/11) PASS, `goal.md` `done`, merge `dev` | Digest vérifié en Phase 2 |

## Travaux à venir
