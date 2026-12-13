# Journal g0005-m4

> Les chemins de preuves en texte simple désignent des pièces historiques absentes du dépôt livré. Le journal conserve leur emplacement et les observations de leur auteur.

## 24 novembre 2026 — Première tranche indépendante

La branche `goal/g0005-m4` part de M3 à `966fa7dbee0ee61bc9a338d5b6b2432eccf114f5`. Le contrat `ListWorktrees` reprend les définitions communes de projet et de curseur introduites sur M3. Le périmètre fixe l’inventaire d’un dépôt rattaché, la provenance de la branche réservée, la couverture de collecte et la réautorisation à chaque page. REQ-GIT-001 et AC-F010-001 sont reliées au premier essai de lecture de T-F010-001.

`/root/worktree_audit`, Terra 6.1 ultra, compose huit chemins dans l’arbre `9f7709880c27398855193dc0124f5b271ff75885`, au-dessus de `aca95609`. Spec `/root/m3_composition_spec`, Terra 6.1 ultra, vérifie la portée, les états inconnus et la séparation entre inventaire et décision d’adoption. Standards `/root/m3_composition_standards`, Sol 6.1 ultra, vérifie la fermeture des réponses, les références, les fixtures et l’identité des entrées de validation. Les deux avis autorisent l’intégration documentaire. Projection et blobs (`../../../evidence/g0005-m4/f010-list-worktrees/20261124-documentary-integration/projection.log`)

Le validateur de la composition `6f2189d` a rendu 0 erreur, 0 avertissement, 415 fichiers, 434 empreintes, 27 schémas, 48 documents et 3 834 liens. Les entrées du contrôle et les deux cibles de liens suivies M2 sont identiques sur l’arbre intégré. Les seules différences avec cette composition concernent les deux nouveaux tests Python F006, hors du validateur. Les 35 contrôles statiques de forme F010 et `git diff --check` sont acquis. Sortie du validateur (`../../../evidence/g0000-v1/ipc-contract-composition/20261124/validate.log`)

ROOT importe les huit blobs relus, reconstruit exactement l’arbre et intègre `92b8cd4697ee1caacded9752cdb932cf17a3f22b` dans `fd72e00117987112feb1c3b2704bacd1fb995293`. La branche `task/g0005-m4/f010-documentary` est supprimée par `git branch -d` après contrôle d’ascendance. Le registre Git confirme son absence et le checkout unique reste à `goal/g0003-m2@a4b5ed0`. Reçu d’intégration (`../../../evidence/g0005-m4/f010-list-worktrees/20261124-documentary-integration/integration.json`)

Le premier test IPC reste à exécuter en Docker sur le banc isolé. L’export commun `120f95a` conserve le test `791d78a`. Après reprise attestée du banc et fin de F003 puis F005, le mode `run-independent` exécute le filtre `t_f010_001_lists_dirty_external_worktree_without_mutation` avec Git 2.39 ou supérieur. Le raccord du daemon, la pagination réelle, l’adoption Q-10, F009, F016 et les scénarios M4 gardent leurs validations propres. [Reprise des essais](../g0000-v1/journal.md#reprise-commune-des-essais-ipc)

## 24 novembre 2026 — Contrat de lecture GetDiscoveryReceipt

`/root/worktree_audit`, Terra 6.1 ultra, isole une tranche F009 et F016 sur `fd72e00`. Elle sépare le reçu canonique immuable, la fraîcheur courante, l’état d’usage et les références d’invalidation et de validation. Le watermark lie ces états à la collecte. L’historique paginé est borné à 100 références par page. Le daemon vérifie le projet, les sources et l’autorité avant le rendu et à chaque page. La couverture se rapporte à l’historique visible et autorisé. Les références se rapprochent du flux ou du port F002 selon accès et rétention. Le contrat exige des preuves serveur pour la pagination, les appartenances et les ACL.

Spec `/root/m3_composition_spec`, Terra 6.1 ultra, relève sur `6907b403` que la collecte disponible mais lacunaire et le curseur expiré doivent mener à deux résultats distincts. L’auteur précise `incomplete` dans le premier cas et `ResyncRequired/CURSOR_EXPIRED`, `after_refresh` et nouvelle première page dans le second. Standards `/root/m3_composition_standards`, Sol 6.1 ultra, vérifie les trois fixtures, les variantes fermées, le maintien de F006/F010 et les dérivés. Les deux revues acceptent le correctif exact `28a5a5c4716af7fe6e06134d9b6a3266221fcf8a`. Les entrées des 29 contrôles statiques sont identiques et leurs résultats restent applicables.

Le validateur final rend 0 erreur et 0 avertissement sur 418 fichiers, 437 empreintes, 27 schémas, 51 documents et 3 837 liens. Le relevé initial porte les onze blobs et le relevé de correction les quatre remplacements. ROOT rapproche les deux, vérifie les octets et les 437 empreintes puis reconstruit l’arbre exact. Le commit de tâche `d28a1b45f8c2a59b627118f6c3dad51fb6e2a3bd` est intégré dans `37d4431852d7ca9187e228c9bfc51d1738eb4b42` sur la branche M4. La branche de tâche intégrée est supprimée par `git branch -d`. Le seul checkout reste à `goal/g0003-m2@a4b5ed0` avec un index sans modification préparée. Contrôle final (`../../../evidence/g0005-m4/f009-discovery-receipt/20261124-contract/validate-cursor.log`) · Reçu d’intégration (`../../../evidence/g0005-m4/f009-discovery-receipt/20261124-contract/integration.json`)

Le raccord IPC et les essais T-F009-004/005/008/011 restent `not_run`. Le reçu immuable doit pouvoir être relu lorsqu’il dépasse le plafond de trame. ROOT conserve ce contrat de transport et son essai d’intégralité comme dépendance de F009/F016 pour la V1.

Après intégration et fin des lecteurs, ROOT retire l’export documentaire et l’index Git privés de validation. Les 456 fichiers de l’export correspondent aux blobs de la base ou du commit intégré. Les deux chemins ont disparu. Les recettes, le relevé final et le reçu d’intégration restent dans le pack.

## 24 novembre 2026 — Taille du reçu et chemin de lecture

ROOT et `/root/m3_composition_spec` (Terra 6.1 ultra) rapprochent F009 `37d4431` et le candidat F006 `5a883a8` avec `codebase-design`. La trame est limitée à 8 MiB. Les justifications et identifiants ainsi que les collections `query_ids`, `candidate_ids` et `source_refs` n’ont pas de maximum dans le schéma du reçu. La table existante porte les métadonnées et le hash. Les seules insertions relevées sur cet arbre sont celles des fixtures de Store. Ces éléments ne prouvent aucune limite sur la taille du reçu complet ni sa disponibilité historique.

La piste retenue pour écrire le prochain essai conserve la réponse directe et ajoute une référence d’artefact de type fermé quand le reçu est trop grand. Chaque page d’une même collecte doit reprendre le même contenu ou la même référence et le même watermark. L’artefact désigne les octets canoniques de ce reçu sous le projet, avec format, taille et digest. `ReadArtifact` peut réutiliser les offsets et le plafond de 1 Mio du candidat F006. Chaque bloc vérifie l’accès courant au projet, au reçu et à ses sources. La collecte d’historique peut expirer indépendamment de la conservation du reçu.

Pour le futur contrat de création, ROOT retient l’UUID alloué par le serveur comme `receipt_id` du domaine et comme `result_ref` du reçu de commande commun. Le writer engage l’identité, le lien au projet et la référence live aux octets canoniques RFC 8785 avec le reçu de commande. Le rejeu idempotent retrouve le même `result_ref`. La référence de lecture réutilise cet identifiant borné et le format `unleash.discovery.v1`. La règle vaut pour les créations V1. Les anciennes lignes de métadonnées ne fournissent des octets que si leur contenu exact reste vérifiable. La rétention du reçu historique suit Q-12 indépendamment du curseur de consultation.

Le premier essai de bout en bout doit récupérer et vérifier un reçu dont la réponse complète dépasse 8 MiB, puis constater un refus au bloc suivant après révocation. Compléter par la limite de trame, la rétention et la coexistence F006 sur la composition exacte. Analyse de contrat uniquement et essais `not_run`.

## 24 novembre 2026 — Contrat de lecture par blocs F009/F016

`/root/worktree_audit` (Terra 6.1 ultra) rédige la création, la conservation du reçu et les oracles. ROOT compose F009 `37d4431` et F006 `5a883a8`, puis ajoute les schémas, les fixtures et le rattachement de `ReadArtifact` à PAR-KNOWLEDGE-05. Les deux variantes partagent l’enveloppe de lecture par blocs. Le reçu F009 conserve la même représentation sur chaque page d’une collecte et la lecture réapplique les droits au bloc suivant. Le premier contrôle documentaire rejette `receipt_artifact` avec le schéma antérieur et relève les routages des nouvelles requêtes encore absents. Le schéma et les routages corrigés passent la validation.

Spec `/root/m3_composition_spec` (Terra 6.1 ultra) relève sur `550d880f` qu’une justification de plus de 8 Mio ne tient pas dans la commande et que les entiers des nouveaux reçus doivent être bornés avant canonisation. Standards `/root/m3_composition_standards` (Sol 6.1 ultra) confirme les schémas fermés, les fixtures et la parité catalogue/Rust. ROOT remplace la préimage par un reçu de 8 805 155 octets construit à partir de 20 000 références de sources. L’oracle produit exige des découvertes conservées sous la limite de trame et leur agrégation par le daemon. Le profil de création accepte les entiers de 0 à 2^53−1 avec leurs minimums métier. La suite Python vérifie cette frontière et son dépassement sur les sept champs concernés. [RFC 8785, annexe B](https://www.rfc-editor.org/rfc/rfc8785.html#appendix-B)

Les deux revues statiques acceptent le delta final `f917d9f03132bd03cd2bcf9720920129eb177df4`. `regen.py` reconstruit les deux dérivés en conflit après égalité vérifiée des métadonnées des manifests parents. `validate.py` termine à 0 erreur et 0 avertissement sur 426 fichiers, 445 empreintes, 27 schémas, 59 documents et 3 851 liens. La branche `task/g0005-m4/discovery-artifact-contract@d7cd82d3555ecfb991de2837c1d304d0736c66b4` fixe l’arbre avec `37d4431` et `5a883a8` comme parents. Un seul checkout reste à M2 et l’index partagé n’a aucune modification préparée. Contrôle final (`../../../evidence/g0005-m4/f009-discovery-artifact/20261124-contract/validate-candidate-v2.log`) · Reçu de branche (`../../../evidence/g0005-m4/f009-discovery-artifact/20261124-contract/candidate-ref.json`)

Après reprise du banc, exécuter sur cet arbre `cargo test --locked --offline -p unleash-protocol --test test_operations_catalog` et `python -m unittest discover -s tools/design-package -p test_discovery_artifact_contract.py -v` dans Docker. Un même filtre Rust contrôle les deux rattachements de `ReadArtifact` à la parité de cette composition. Les deux suites et la création puis lecture par blocs sur le socket restent `not_run`.

Après la fin des revues, ROOT rapproche les 466 fichiers de l’export temporaire des blobs de `d7cd82d`. L’export et les deux index privés sont retirés après contrôle des lecteurs, soit 5 457 724 octets logiques. Les validations, les reçus et la branche candidate conservent les entrées exactes pour la reprise.

## 24 novembre 2026 — Premier parcours socket F009

Sur `d7cd82d`, `/root/m3_run_path` (Terra 6.1 ultra) prépare le scénario Rust et `/root/worktree_audit` (Terra 6.1 ultra) précise les interfaces et les oracles. Les mandats sont sous ROOT sur Codex1. ROOT ferme les trois payloads, la réponse causale de `GetCommandReceipt` et les cinq exemples. La page renvoie le registre projet effectivement visité avec son observation datée, même vide. Le scénario vérifie la page entière et le reçu après redémarrage, le retry d’une décision déjà engagée, puis le refus de lecture et de décision depuis un second projet autorisé.

Spec `/root/m3_composition_spec` (Terra 6.1 ultra) vérifie le témoin de couverture, le refus croisé, l’immutabilité et les règles du curseur. Sur une nouvelle commande de découverte, une collecte expirée rend `ContractViolation/DISCOVERY_CURSOR_EXPIRED` avant engagement, avec reprise depuis la première page. Standards `/root/m3_composition_standards` (Sol 6.1 ultra) vérifie les schémas, les cinq fixtures, les API Rust employées et la compatibilité avec F011 sur `f5607ee`. La revue Spec finale confirme le delta documentaire seul sur `bd1a971`.

Le validateur exact (`../../../evidence/g0005-m4/f009-discovery-producer/20261124-socket/validate-v3.log`) rend 0 erreur et 0 avertissement pour 431 fichiers, 450 empreintes, 27 schémas et 64 exemples. La branche `task/g0005-m4/discovery-producer-socket@5a19f511442b04b0920ee13cce060561b40c5062` scelle 16 chemins sur `d7cd82d`. Reçu de branche (`../../../evidence/g0005-m4/f009-discovery-producer/20261124-socket/candidate-ref.json`)

Le premier échec attendu se trouve sur `DeclareWorkIntent`, absent du routage actuel. Le filtre Rust reste `not_run`. À 11:16:31 UTC, Docker Desktop affiche encore `stopping` dans la même session. Après le rétablissement attesté du banc et les séquences déjà préparées, exécuter le filtre du reçu de branche sur ce SHA. La migration, l’écriture et la lecture autorisée du daemon suivent le premier échec constaté. Les tests de pagination, d’usage effectif et du reçu volumineux restent ouverts. Observation Desktop (`../../../evidence/g0005-m4/f009-discovery-producer/20261124-socket/docker-desktop-status.log`)

L’export du scénario F009 et ses 3 index privés ont été retirés après les revues. Les 471 fichiers ont été rapprochés des blobs du candidat. Le retrait vérifié représente 5 551 533 octets logiques. Preuve de retrait (`../../../evidence/g0005-m4/f009-discovery-producer/20261124-socket/retirement.json`)

## 26 novembre — Inventaire Git et reçus synchrones

Le premier essai Docker F010 sur `521f859` termine à 1 échec, code 101. `CreateProject` rend `Accepted` et le test attend `Completed`. L’appel d’inventaire reste à atteindre. Sortie du premier essai (`../../../evidence/g0005-m4/ipc-raccords-20261124/s1-red-521f859.log`)

Sur le worktree M4 existant, `/root/m3_run_path` ajuste le prérequis du scénario. Il accepte `Accepted` ou `Completed`, vérifie les identifiants et les révisions, puis attend le dépôt rattaché via `GetProject`. Les assertions de branche, d’OID et d’état dirty restent en place avec les quatre comparaisons d’octets. `/root/m2_v021_spec` vérifie le diff indépendamment. ROOT scelle le seul fichier de test en `fa49ea756852bff5c389ef45627ed6fd05851b43`, sur `e69dc6b`. `git diff --check` rend 0. Les autres changements locaux de GLM restent dans leur worktree.

Exécuter `cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f010_list_worktrees_ipc t_f010_001_lists_dirty_external_worktree_without_mutation -- --exact` comme premier filtre Docker sur `fa49ea7`. Ce filtre et le contrôle DTO ciblé restent `not_run`.

Le prévol du conteneur `unleash-bench-m4-20261125` observe Git 2.39.5 à 00:17:09 UTC le 25 novembre. Le filtre IPC C4 sur `a6cb8cf` termine à 101 avec `GitVersionUnsupported` à 07:43:35 UTC. Le prévol historique dépasse le minimum 2.39 d’ADR-09. La relecture de `/root/m3_run_path` constate que la fixture fixe `PATH=/usr/bin:/bin` et que le daemon transmet son propre `PATH`. Sur `fa49ea7`, le contrôle de version transforme aussi les erreurs d’exécution autres que le délai en `VersionUnsupported`. Les traces historiques ne montrent pas quel exécutable répondait au daemon. Prévol historique (`../../../evidence/g0000-v1/bench/20261124/logs/preflight-20261125.log`) · Cycle C4 (`../../../evidence/g0005-m4/ipc-raccords-20261124/cycle-c4-driver.log`) · Sortie IPC (`../../../evidence/g0005-m4/ipc-raccords-20261124/c4-g1-s1-ipc.log`)

Avant le filtre F010, comparer les deux recherches de Git sous le même profil de lecture dans le banc du test. Conserver les chemins résolus, la version, la sortie d’erreur et les deux codes. Si les deux appels répondent avec Git 2.39 ou ultérieur, poursuivre le filtre. Le contrôle dans Docker reste `not_run`.

```sh
probe_git_version() (
    PATH=$1
    export PATH
    printf 'PATH=%s\n' "$PATH"
    command -v git || exit 127
    /usr/bin/env -i PATH="$PATH" GIT_ATTR_NOSYSTEM=1 GIT_CONFIG_GLOBAL= \
        GIT_CONFIG_NOSYSTEM=1 GIT_NO_LAZY_FETCH=1 GIT_OPTIONAL_LOCKS=0 \
        GIT_TERMINAL_PROMPT=0 LC_ALL=C \
        git --no-replace-objects -c core.fsmonitor=false -c protocol.allow=never --version
)
daemon_status=0
fixture_status=0
probe_git_version "$PATH" || daemon_status=$?
probe_git_version /usr/bin:/bin || fixture_status=$?
printf 'daemon_status=%s fixture_status=%s\n' "$daemon_status" "$fixture_status"
test "$daemon_status" -eq 0 && test "$fixture_status" -eq 0
```

`/root/worktree_audit` rapproche les traces avec `diagnosing-bugs`. Le processus C4 atteint `ListWorktrees` sur le socket après le rattachement du dépôt. Le code 101 vient du refus `CapabilityDenied/GitVersionUnsupported`, reçu avant les assertions d’inventaire, après 17,93 s. Le journal du cycle attache le cas à `a6cb8cf` et ne donne pas la ligne historique complète. Les autres gates C4, dont le build et Clippy, s’arrêtent sur `E0432` avant un nouveau test produit. `6856860` remplace l’import fautif par `crate::from_json_str_strict` et `e69dc6b` corrige les deux appels. Les changements sont présents sur `fa49ea7`. Le contrôle ciblé du DTO reste ouvert. Sortie du build C4 (`../../../evidence/g0005-m4/ipc-raccords-20261124/c4-g0-build.log`)

La lecture Docker du 26 novembre retrouve `unleash-bench-m4-20261125` sous `44201685`, démarré le 25 novembre à 00:16:55 UTC, image `2d81ec8639f1`, `ExecIDs=null`. Son `PATH` configuré est `/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`. Il diffère du `/usr/bin:/bin` de la fixture. Ni cette configuration ni le prévol de 00:17 n’identifient le Git lancé par le daemon de C4. Le delta vers `fa49ea7` conserve le repli de version sur les erreurs de lancement ou de commande, hors délai.

Appliquer RETEX-004 à la reprise. Si les deux sondes réussissent et que le filtre exact reproduit le refus, relever dans le processus du test son seul `PATH`, le chemin résolu et le code et les sorties bornées de la commande de version avec le profil de l’inspecteur. Cette mesure doit départager le choix de l’exécutable, l’échec de la commande et l’interprétation de la sortie. Les deux sondes et le filtre sur `fa49ea7` restent `not_run`.

L’arbitrage A1 s’applique sur la tête après cascade. `CreateProject` et `ReviseProject` engagent leur effet dans la transaction du reçu. L’inventaire A1 doit couvrir les commandes synchrones et différées. Vérifier `Completed` pour un nouvel effet entièrement engagé et `Accepted` pour un traitement encore en cours. Relire les reçus conservés à l’identique, dont les `Accepted` historiques, et maintenir les refus de lignée et de tombstone. La qualification reprend les tests IPC de révision et restauration, les suites d’idempotence et d’atomicité et les scénarios F009/F010. Décision A1 de ROOT du 25 novembre (`../../../evidence/g0000-v1/orchestration.md`)

### 26 novembre — Recette F010 sur un seul transfert

La recette a été préparée sur `fa49ea756852bff5c389ef45627ed6fd05851b43`. Les deux cibles présentes sont `t_f010_001_lists_dirty_external_worktree_without_mutation` et les sept tests `unleash-protocol::worktrees::tests`. La recette invitée vérifie l’estampille du transfert et les empreintes de 15 entrées ciblées du candidat. Elle compare les deux recherches de Git avec les arguments et variables autorisées par le profil de lecture, puis exécute les cibles dans le même appel journalisé. Elle relève les exécutables résolus, les sorties bornées des sondes et les codes des deux tests. Une issue DTO hors terminal reconnu conserve son code même si le filtre IPC a échoué. Les deux sondes observent le banc et le profil de la fixture. L’exécution Git lancée par le daemon du test conserve son contrôle distinct si le refus se reproduit. `sh -n` et ShellCheck rendent 0. Compilation et essais restent `not_run`. Recette invitée (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-inventory.sh`) · Entrées de la base (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-fa49ea7-inputs.sha256`)

`/root/m3_run_path` recalcule les 15 empreintes depuis Git et vérifie la transmission du SHA et du manifeste à `bench.sh run`. La relecture confirme la conservation de stdout, stderr et du code terminal de chaque étape. ROOT borne aussi la taille des fichiers temporaires au niveau de la sous-coquille qui exécute les sondes. SHA-256 de la recette finale `9c91079ef5abb58be5c6bf84b71e7b1f93e9e3f57096a9090c4d05e74da42d62`. SHA-256 du manifeste `07e548b48c28cefd7660cc1d0d0947221d984916103fe337658554dda798d696`.

Après coordination avec Hector Ops, enchaîner depuis la racine avec le préfixe RTK dans le même appel shell. Le label réserve une source distincte des exécutions historiques, avec un seul transfert. La commande vise le candidat diagnostique décrit ci-dessous.

```sh
set -eu
bench=.claude/evidence/g0000-v1/bench/20261124/bench.sh
evidence=.claude/evidence/g0005-m4/ipc-raccords-20261124
container=unleash-bench-m4-20261125
sha=4722c4fac5e22f9f72ebc7dc9c1c323f44ac9fa3
label=f010-4722c4f
log=$evidence/$label-inventory.log
test ! -e "$log"
sh "$bench" preflight "$container"
sh "$bench" source "$container" "$label" "$sha"
UNLEASH_BENCH_SOURCE_LABEL="$label" sh "$bench" run "$container" "$label-inventory" \
    "$log" 3600 /bin/sh -c "$(cat "$evidence/f010-inventory.sh")" f010-inventory "$sha" \
    "$(cat "$evidence/$label-inputs.sha256")"
```

Le patch GLM d’origine de `git_inspector.rs` et `worktree_inventory.rs` vaut `735cc4d8be424d4db822f66526dc8c5eaa077fa91900ea4e1c7c1f5e269cc258` et son contrôle Git inverse passe avant la correction. ROOT adapte ensuite une ligne de `worktree_inventory.rs` pour que le motif `GitUnavailable { .. }` corresponde à la variante à champs. L’empreinte intermédiaire du fichier corrigé vaut `fbf8979c8c8680225ae44941fa0e5c2c6520c85c3398e58b0ca471bd9eb9865a`. L’inversion de cette ligne redonne exactement l’empreinte du fichier GLM. Patch d’origine (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-glm-diagnostic.patch`) · Reçu des octets (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-glm-diagnostic.json`)

### 26 novembre — Erreurs du contrôle de version Git

Le log C4 (`a6cb8cf`, code 101) donne `CapabilityDenied/GitVersionUnsupported` lors de `ListWorktrees`. Le prévol Git 2.39.5 ne porte pas sur le sous-processus de cet appel. `/root/m3_run_path` confirme que le contrôle de version de `fa49ea7` transforme des erreurs de lancement ou de lecture en version non prise en charge. Il effaçait ainsi la catégorie de lancement ajoutée par GLM. Sortie Docker C4 (`../../../evidence/g0005-m4/ipc-raccords-20261124/c4-g1-s1-ipc.log`)

ROOT fige les deux fichiers en `4722c4fac5e22f9f72ebc7dc9c1c323f44ac9fa3`, parent direct `fa49ea7`. `git_version` propage l’erreur de la commande. Une commande lancée avec un statut non nul transmet l’étape et le statut. Le parseur garde le refus pour Git inférieur à 2.39. Le lancement garde sa catégorie dans le message, sans chemin ni sortie Git, et sa projection IPC historique. `launch_kind` devient une fonction ordinaire, car `std::io::Error::kind` n’est pas `const` dans Rust 1.94.1. Spec et Standards ont relu le raccord. Le commit contient seulement les deux fichiers diagnostiques et `git diff --check` rend zéro. [Source Rust 1.94.1](https://github.com/rust-lang/rust/blob/1.94.1/library/std/src/io/error.rs#L967-L975)

Le manifeste SHA-256 `f86990794a27cbb5e2547e5efb5e2b7e5da4e7550e8b7c07c5370e8968fd7089` couvre les 15 entrées de la recette. Treize restent identiques à `fa49ea7`. Les deux autres sont les fichiers du commit. Les 15 empreintes concordent aussi avec l’archive Git de 13 639 680 octets produite avec le périmètre du banc. ROOT retient ce candidat pour observer le prochain terminal F010 sur un transfert. La cause précise du refus C4 reste ouverte et les essais Docker sont `not_run`. Manifeste du candidat (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-4722c4f-inputs.sha256`)

### 27 novembre — Première exécution de l’inventaire F010

`/root/m2_standards_c2` (Codex2, Sol 6.2 Max, parent `/root`) recalcule
les 15 empreintes depuis `4722c4fac5e22f9f72ebc7dc9c1c323f44ac9fa3`.
Il repère le renderer requis par `unleash-gui` et absent de l’archive
Git. ROOT transfère une fois le SHA sur `44201685`, Linux ARM64, réseau
`none`. L’installation hors ligne et le build du renderer rendent 0.
La recette contrôle ensuite les 15 entrées et les profils du daemon et
de la fixture. Chaque prévol Git termine à 0 avec Git 2.39.5.

Le test socket compile réellement et échoue à la ligne 229 sur
`GitVersionUnsupported`. Le contrôle Docker rend 101 avec 0 réussite,
1 échec et 0 ignoré pour le socket. La capture `read_up_to` de
`git_inspector.rs` demande `data.get(..room)` même si `room` dépasse
la taille du segment. Le segment court est alors perdu. Le prochain
essai doit confirmer l’effet de sa conservation sur la lecture réelle
de la version Git et sur l’inventaire du worktree de fixture.

La suite `worktrees::tests` termine à 101 avec 4 réussites, 3 échecs et
0 ignoré. La désérialisation accepte `page_size: null`. La fixture du
curseur produit 510 octets avant d’en demander 512. Le cas de casse
utilise un digest composé de chiffres, que `to_uppercase()` laisse
identique. ROOT conserve les tests et prépare ces corrections bornées.
Le checkout `ipc-raccords` porte des modifications de discovery F009.
Sa copie de travail reste disponible à son propriétaire.

ROOT réutilise `.claude/worktrees/g0003-m2-npm-advisories`, propre
sur `c49f1a4`, conserve la branche d’origine et lance
`task/g0005-m4/f010-inventory-repair` depuis `4722c4f`.
`/root/m2_standards_c2` est seul écrivain de `git_inspector.rs` et
`worktrees.rs`. Le filtre socket et les sept cas protocole existants
doivent passer sur le candidat dans le même banc. Après qualification
et intégration, ROOT rend le checkout à `npm-advisories` et retire
la branche de correction devenue inutile.

`/root/m2_standards_c2` rend `6168c05cfcc8f92609e00dd78399ccd272c91798`.
ROOT recalcule les 15 empreintes et ne relève que les deux fichiers
autorisés modifiés. Les entrées du renderer sont identiques. Le même
banc réutilise `dist` et transfère `6168c05` avec `resync`. Les profils
Git rendent 0 et 0. Le test socket réussit avec zéro échec ni ignoré et
confirme la conservation des octets du fichier, de l’index, de HEAD et
de la ref. Les sept cas protocole réussissent, zéro échec ni ignoré,
deux filtrés. Terminal 0 au banc.

`/root/m3_ast_c2` donne GO sur le delta de lecture et les oracles.
Les formes numériques `50.0` et `5e1` reconnues par le schéma et le
cas de pagination réelle gardent leur qualification propre. Rustfmt
relève deux hunks de forme dans `git_inspector.rs` et huit hunks
hérités du fichier F009. Clippy expire après la borne de 240 s. Le
banc rend 3 avec 124 côté invité et aucun marqueur terminal. ROOT
retrouve ensuite le banc inactif. Clippy reste non vérifié. Le lot
attend ces contrôles et l’intégration sur la branche du jalon.

Premier essai (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-4722c4f-inventory.log`) · Témoins du correctif (`../../../evidence/g0005-m4/ipc-raccords-20261124/f010-6168c05-inventory.log`)

### 27 novembre — Port du producteur ListWorktrees

`/root/m2_standards_c2` porte les dix hunks de Rustfmt dans
`cb1111ff2f82408035881c81d3e87efec6cea6e8`. Sur ce SHA, dans le
même banc `44201685`, fmt et les huit essais d’inventaire rendent 0.
Clippy termine avec une erreur `single_match_else` dans
`git_inspector.rs:665`. `c858fb2451bd45cfeb2b23488e89d97f65db71d6`
reprend le `if let`, le traitement d’échec et la capture identiques.

ROOT porte sur `task/g0005-m4/f010-inventory-port@8b896edff6daba970e8f92659d4cd59bc76fa79d`,
issu de `37d4431`, onze chemins comprenant le routeur daemon, le
producteur, la projection Store, les DTO et le témoin IPC. Les blobs
de ces chemins concordent avec `c858fb2`. Les schémas, migrations,
exemples F010 et autres tests hérités gardent la base M4. Le manifeste
du banc contient 18 empreintes contrôlées. `/root/m3_ast_c2` relit le
port sans écrire. ROOT exécute les essais et les contrôles de cette
composition dans Docker avant intégration.

Sur `8b896ed`, Rustfmt termine à 0. Le test socket et les sept cas
protocole passent. Clippy termine à 101 sur `assigning_clones` dans
le seul témoin IPC. `92424830b89884b06e6b2f6c981d051b68b4e43a` utilise
`clone_into` pour la même commande de fixture. Les assertions et les
fichiers produit gardent leurs octets. ROOT contrôle le formatage,
les huit cas et Clippy sur ce candidat exact.

Le banc `44201685` confirme `92424830b89884b06e6b2f6c981d051b68b4e43a`,
18 empreintes, Git 2.39.5 dans les deux profils, 1 cas IPC et 7 cas
protocole réussis, zéro échec ni ignoré. Les contrôles ci-dessous
terminent à 0, chacun avec son marqueur terminal.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f010_list_worktrees_ipc t_f010_001_lists_dirty_external_worktree_without_mutation -- --exact
cargo +1.94.1 test --locked --offline -p unleash-protocol --lib worktrees::tests::
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-protocol --lib --test t_f010_list_worktrees_ipc -- -D warnings
```

ROOT fusionne sur `goal/g0005-m4@1e8a61dd60f30a957c6e63665f5300bb0a963a3b`.
L’arbre `fd2eaacf7ab7cdfc05c219b1fa3e07d31e465958` est identique à
celui testé. `git diff --check` passe et le worktree est propre.
La contre-revue du port `8b896ed` couvre les mêmes fichiers produit.
Le témoin constate la lecture du worktree modifié sans changer ses
octets, l’index, HEAD ni sa ref. Pagination, préparation et adoption,
matrice de plateformes et écart de décodage de `50.0` et `5e1`
restent ouverts.

ROOT retire `task/g0005-m4/f010-inventory-port` après vérification de
son ascendance. La ref est absente. Le worktree réutilisé revient à
`task/g0003-m2/npm-advisories@c49f1a45677aae306b41b3a3e86a6957f9220b5f`,
propre. `f010-inventory-repair@c858fb2` contient aussi des changements
F009 à réconcilier. Le worktree M4 d’origine contient du travail F009
réservé. Le banc Docker M4 reste réutilisable pour les suites de ce jalon.
Les trois journaux du contrôle accepté de `9242483` sont résumés
ci-dessus puis retirés. L’absence des trois chemins est vérifiée,
pour 5 695 octets logiques. La recette et les empreintes restent utilisables.

### 27 novembre — Pagination de ListWorktrees

ROOT reprend le checkout propre `.claude/worktrees/g0003-m2-npm-advisories`
sur la branche `task/g0005-m4/f010-stable-pages@1e8a61d`. La ref d’origine
`task/g0003-m2/npm-advisories@c49f1a4` est conservée. `/root/m2_standards_c2`,
Codex2, parent `/root`, est seul écrivain du test
`crates/unleash-daemon/tests/t_f010_list_worktrees_ipc.rs`. À une entrée
par page, le curseur doit restituer la seconde entrée dans la même
collecte malgré une modification du worktree de fixture. L’oracle
couvre l’ordre, la couverture et le curseur final nul. Le premier
écart attendu est `LOCAL_RESOURCE_EXHAUSTED`. ROOT vérifiera le test
sur le banc hors réseau. Preuves dans `.claude/evidence/g0005-m4/f010-stable-pages/`.

`fc399c60f8dee233a9c9f5bd7a7538b273b70dc3` conserve les assertions
d’inventaire et ajoute le cas
`t_f010_001_pages_keep_the_same_worktree_collection_after_a_file_change`.
ROOT exécute ce filtre sur le banc `44201685`. Le même agent examine
en lecture seule les ports de pagination à réutiliser avant la correction.

Le témoin s’exécute sur `fc399c6` après prévol. L’inventaire initial
complet passe et la première page de taille 1 rend
`ResourceBusy/LOCAL_RESOURCE_EXHAUSTED` à `t_f010_list_worktrees_ipc.rs:334`.
Zéro réussite, un échec, zéro ignoré, un filtré, terminal 101. Aucun
correctif produit n’est encore évalué. Le témoin initial d’inventaire
et son contrôle doivent être rejoués avec le correctif.

Le relevé ne trouve aucun registre de collecte paginée. Le lecteur
projet/dépôt du Store et le contrôle de lecture IPC sont réutilisés.
ROOT affecte au même écrivain le registre privé du daemon et sa
pagination. Choix initial pour la campagne, échéance monotone 120 s
et budget cible de 16 collectes et 16 Mio. La portée, l’association
du dépôt, la lignée, la taille de page et le watermark restent liés
à la collecte. Les tests d’expiration et de portée suivent dans ce lot.

Sur `f03b5a2ebaea86c482fa3d19ed58e60ae356554c`, le banc
`44201685` rend deux réussites sur `t_f010_list_worktrees_ipc`,
trois réussites sur `worktree_inventory::tests::f010_pagination_`,
zéro échec ni ignoré et Clippy strict à 0. Rustfmt demande 13
changements dans le producteur et son témoin. `/root/m2_standards_c2`
en reprend le formatage seul.

`/root/m4_pagination_verify_c2`, Codex2 Sol 6.2 Max, parent `/root`,
relit en parallèle le même SHA. Son GO couvre l’association du dépôt
et la portée relues à chaque page, l’ordre, la couverture, l’échéance
monotone et les bornes de rétention. L’unitaire mesure la limite du
nombre de collectes. La facturation en octets JSON compacts et la borne
de trame sont relues dans le code. Les refus de portée et le watermark
sont vérifiés au niveau du cache. Le scénario socket couvre les deux
pages et la mutation du fichier entre elles. Preuves ROOT
`.claude/evidence/g0005-m4/f010-stable-pages/`.

`90d6d7b92ae63327593a523472e4e4042c350a0d` porte les 13 hunks de
Rustfmt, sans modification d’oracle. ROOT prépare
`task/g0005-m4/f010-pagination-port@f1bdf040623644fabbf5c731ebb88f3764721780`
après `e67dcba`. Les quatre fichiers daemon et tests reprennent
les blobs de `90d6d7b`. Les schémas, outils et catalogue de
`e67dcba` gardent leurs octets. Le GO de contre-revue reste applicable.

Dans le banc `44201685`, Linux ARM64 hors réseau, ROOT exécute
sur la composition exacte les contrôles suivants. Les quatre
terminaux rendent 0.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f010_list_worktrees_ipc
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib worktree_inventory::tests::f010_pagination_
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --lib --test t_f010_list_worktrees_ipc -- -D warnings
```

Deux cas socket et trois unitaires réussissent. Zéro échec ni
ignoré. Les deux pages reprennent la même collecte avant et après
mutation. Le cache expire après 120 secondes et conserve au plus
16 collectes et 16 Mio mesurés en JSON compact. ROOT avance
`goal/g0005-m4` par fast-forward sur `f1bdf04`, arbre
`65e90f288fc1b7e7992b1a6711c4292fb3f75085`, état Git propre.
Les preuves d’adoption et le profil natif restent distincts.

ROOT retire les branches intégrées `f010-stable-pages` et
`f010-pagination-port` sans force, avec absence Git vérifiée.
Le worktree de composition revient propre à
`dependency-advisories@a176e7a`. Le checkout de l’écrivain est
réutilisé pour A1. La ref d’origine `npm-advisories@c49f1a4`
reste disponible. Après résumé et revue, ROOT retire les neuf
logs F010 ci-dessus et les trois nouveaux logs du contrat
F009/F016, soit 20 458 octets logiques. Le premier échec du
producteur F009 garde son pack.

### 27 novembre — Contrat de lecture par blocs intégré

ROOT réutilise le checkout `.claude/worktrees/g0003-m2-dependency-advisories`
propre, en conservant `task/g0003-m2/dependency-advisories@a176e7a`.
Le port `task/g0005-m4/discovery-artifact-port` compose `1e8a61d`
et le contrat revu `d7cd82d`. La fusion ne signale aucun conflit.
Les blobs du dossier, de ses outils et du catalogue Rust sont
identiques à ceux de `d7cd82d`. Ses deux revues restent applicables.

Le candidat exact `e67dcbac56fcf5db8c81758e6a3af30520f4b163` est
transféré par archive au banc `3ddb8d3869d9`, Linux ARM64 isolé.
`cargo +1.94.1 test --locked --offline -p unleash-protocol --test test_operations_catalog`
rend une réussite, zéro échec ni ignoré, terminal 0. Il compare les
204 opérations et le rattachement de `ReadArtifact`.

Le banc Rust ne contient pas `jsonschema`. ROOT utilise donc Python
3.14.6 et le cache `.claude/cache/design-package/schema-python`
servant aux contrôles du dépôt, avec jsonschema 4.25.1 et referencing
0.37.0. `python3 -B -m unittest discover -s tools/design-package -p test_discovery_artifact_contract.py -v`
rend quatre réussites. `python3 -B tools/design-package/validate.py .`
rend zéro erreur et zéro avertissement pour 426 fichiers, 445
empreintes, 27 schémas, 59 documents et 3 851 liens. ROOT vérifie le
diff et accepte la composition. Les deux contrôles Python sont locaux
et le contrôle Rust est dans Docker.

`goal/g0005-m4` avance par fast-forward sur `e67dcba`, dont l’arbre
`f83042a301a45089eb2baac180a6c07ef3b66102` est celui contrôlé.
Le reçu de discovery, son écriture et sa lecture par blocs sur le
socket gardent leurs validations propres. Le témoin de production
`5a19f51` et le WIP M4 d’origine restent disponibles.

Les refs intégrées `discovery-artifact-port` et
`discovery-artifact-contract` sont retirées par `git branch -d`.
Le checkout de composition reste emprunté pour terminer F010.

### 27 novembre — Premier essai socket du producteur F009

ROOT transfère `5a19f511442b04b0920ee13cce060561b40c5062` au banc
`3ddb8d3869d9`. Les fichiers du renderer et de la toolchain sont
identiques à `f03b5a2`. Le build renderer existant est réutilisé
après comparaison de son manifeste de fichiers
`c9d33bb68075565b0082f357aae358365e0c05986ddaca178d5ffc61afab8d68`.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc t_f009_005_008_reloads_human_discovery_receipt_without_git -- --exact
```

Un échec et zéro réussite ni ignoré, terminal 101.
La première assertion `t_f009_discovery_receipt_ipc.rs:104` attend
`Completed` du prérequis `CreateProject` et obtient `Accepted`.
La recherche, la décision et le reçu ne sont pas atteints. ROOT charge
`/root/m2_standards_c2` de repérer le premier correctif A1 avec
le rejeu historique inchangé. Le journal du banc est conservé dans
`f009-discovery-producer/20261124-socket/`.

La lecture indépendante confirme que le WIP F009 déclare lui aussi
V024. La composition conserve V024 pour le rapport F006 et V025 pour
la dérivation. ROOT réserve V026 au port F009, après qualification de
V025 et vérification des bases ou fixtures qui auraient déjà reçu le SQL
V024 F009. Le SHA du SQL par version reste la preuve d’identité.
Le checkout original, son SQL et ses consommateurs sont préservés.

ROOT réutilise le checkout `.claude/worktrees/g0003-m2-npm-advisories`
sur `task/g0005-m4/a1-create-project@f1bdf04`.
`/root/m2_standards_c2`, Codex2, parent `/root`, est seul écrivain
du témoin A1 de `CreateProject` et du témoin Store de rejeu.
Le premier exige `Completed` et la révision 1 au commit puis
relit le reçu. Le second propose `Completed` lors du rejeu d’un
ancien `Accepted` et attend la réponse historique entière.
Preuves au pack A1 existant. Les autres verbes et les scénarios
de terminal restent hors de ce mandat.

Sur le témoin `dba877af00e834bb22660e6787b4b709394da530`, le
banc `44201685` observe `Accepted` face à `Completed` à la
ligne 99 de `t_f001_005_idempotency_and_revisions.rs`. Le terminal
du test IPC rend 101, un échec. Le cas de rejeu historique de
`t_f002_004_idempotency_lineage` passe, terminal 0. Le writer
retrouve bien l’ancien reçu après redémarrage.

`08ac0635d5bfaac57b1927dc7738bc21c0b31705` change la proposition du
seul `CreateProject` et les attentes correspondantes dans trois
fixtures. `/root/m2_spec_c2` donne GO. La composition passe le
test de reçu IPC, les deux tests d’inventaire et le fichier de rejeu
Store, quatre réussites, zéro échec ni ignoré. Rustfmt retourne 1
sur un import dans le témoin. `/root/m2_standards_c2` reprend ce
hunk. Les trois fixtures affectées gardent leurs validations dédiées.

Sur `cba2886e6eb66606a9c03d489a0a8c3fe315db9a`, le delta est le seul
repli des imports du témoin. Le banc `44201685` confirme Rustfmt et
Clippy strict, terminaux 0. Les quatre cas vérifiés sur `08ac063`
couvrent les mêmes entrées fonctionnelles.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f001_005_idempotency_and_revisions --test t_f010_list_worktrees_ipc
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_004_idempotency_lineage
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-store --lib --test t_f001_005_idempotency_and_revisions --test t_f010_list_worktrees_ipc --test t_f002_004_idempotency_lineage -- -D warnings
```

ROOT avance `goal/g0005-m4` sur `cba2886`, arbre
`25a56df8a0ec71b7820b6cd8ada6fab2975094c4`, par fast-forward.
Le reçu historique `Accepted` reste celui retrouvé au rejeu.
Les deux cas d’inventaire passent sur le comportement corrigé.
Le prochain essai discovery reprend le témoin d’origine après ce correctif.

ROOT retire la ref `a1-create-project` intégrée et réutilise le
même checkout sur `task/g0005-m4/discovery-producer-port`.
Les sept logs A1 résumés sont retirés, 9 218 octets logiques,
après vérification des consommateurs et des chemins. Le relevé A1 reste.

ROOT compose `cba2886` et le témoin `5a19f51` dans
`1c5a90bf56f480278cf2c148c8adb1fb26a37dac`, arbre
`04fcdabc2cc63f4d7fe7c6019ba6cdc7f411c560`. Le validateur Python
rend zéro erreur et zéro avertissement sur 431 fichiers, 450 empreintes,
27 schémas, 64 documents et 3 859 liens. Le banc `3ddb8d3869d9`
reprend le filtre exact du producteur avec les mêmes sources renderer.
Un échec, zéro réussite ni ignoré, terminal 101. Les deux créations
de projet passent. À la ligne 122, le premier `DeclareWorkIntent`
rend `InvalidArgument`, « Type de commande inconnu ou non supporté ».
Le premier raccord attendu est le producteur d’intention.
`/root/m4_pagination_verify_c2` repère les chemins à porter depuis
le WIP F009, avec V025 intégrée en M3 et V026 réservée.

ROOT engage la fusion de `262f1bd` dans `1c5a90b`, branche
`task/g0005-m4/discovery-producer-port` sur le checkout emprunté
`g0003-m2-npm-advisories`. `/root/m2_standards_c2` reçoit l’écriture
exclusive de cette composition, trois conflits de raccord Rust et deux
fichiers dérivés à régénérer. Le validateur, les migrations V022 à V025
et la conservation des deux surfaces IPC bornent l’acceptation. ROOT
garde l’exécution Docker et la promotion au jalon. Le WIP du checkout
`g0005-m4-ipc-raccords` et la branche initiale du checkout emprunté restent
conservés. Les tests M3 et les corrections de lint F012 avancent à part.

`/root/m2_standards_c2` remet `f81d21e7aea12680ab990ad039e1fcd34689f06e`,
arbre `95fba1e359cd64da84bd6e03fa901b62c7f7eefc`, parents `1c5a90b`
et `262f1bd`. Aucun conflit ou écart de `diff --check`. Registre et SQL
V021 à V025 conformes au parent M3. Après régénération, le validateur
documentaire rend zéro erreur et zéro avertissement, 432 fichiers et
451 empreintes. ROOT garde l’acceptation produit sur la composition.

Sur le banc `3ddb8d3869d9`, le build renderer de `f81d21e` s’arrête
sur `vite` absent du conteneur. ROOT réutilise l’artefact construit dans
le banc M3 sur les entrées renderer identiques de `d67e896`, arbre
`6a02bd2f8f025d0cb09b4bf203c99bc77e2ca7c1`. Le transfert dépose les
trois fichiers attendus, archive de 931 840 octets. Les régressions
migration, brouillons, inventaire et reçu sont en cours sur `f81d21e`.

Le V024 discovery apparaît dans le WIP non suivi. Les candidats Git
et les preuves du socle F009 n’établissent aucun déploiement de cette
migration sur une base durable à reprendre. Le port de déclaration
sur cette composition prépare V026 et conserve le V024 du rapport.
`/root/m2_standards_c2` reprend l’écriture du lot, borné à la déclaration,
sa migration et au témoin de rejeu. Le WIP initial reste conservé.

Sur `f81d21e`, sept migrations, dix brouillons, deux inventaires
et un reçu projet passent, sans échec ni ignoré. Le scénario long
échoue ensuite au même premier `DeclareWorkIntent`, ligne 122,
terminal 101. Le témoin autonome `cddaeb46` passe la création de
projet puis confirme le même rouge, 1 échec, 0 ignoré, 1 filtré,
avec le filtre `t_f009_005_replays_one_durable_work_intent` seul.
Pour le vert, il vérifiera le reçu révision 1 au rejeu après redémarrage
et un seul événement lié à cette déclaration. Les deux journaux rouges
et les preuves de composition restent en usage pour le port V026.

`/root/m2_standards_c2` remet `1524547b07d2826d434006004f14e1ddd40c913d`,
V026 pour `work_intents` seule et V021 à V025 byte-identiques au parent
M3. Le banc `3ddb8d3869d9` vérifie une déclaration, un reçu identique
au rejeu après redémarrage et un seul événement durable dans la fixture
autonome. Le filtre rend une réussite et une filtrée. Les sept migrations
passent. Rustfmt rend 1. ROOT commande le candidat d’intégration
`task/g0005-m4/work-intent-integration` dans le checkout emprunté et réserve
le parcours long sur sa branche existante pour le prochain raccord.
`/root/m2_spec_c2` relit le port en parallèle.

Clippy ciblé rend 0 sur `1524547`. La contre-revue accepte le port
fonctionnel et la migration. Le parcours long franchit les deux
déclarations et s’arrête à `DiscoverResources` ligne 168, commande
inconnue, 1 échec et 1 filtré. `/root/m2_standards_c2` remet
`83083e52fd1cf34f2b897eb3fe5e8ea0a501a92b` sur la branche d’intégration,
arbre `30d22d9ed7ab4a09f1270a177da7f2b8b8a7a2d9`. Le port conserve les
migrations et le contrat exacts. Il corrige cinq hunks Rustfmt et garde
le seul témoin autonome à assertions identiques. ROOT lance les gates
spécifiques sur `83083e5`, avec reçus et inventaire de M4.

`/root/m4_pagination_verify_c2` confirme l’ascendance M4, les cinq hunks
de formatage, le témoin autonome identique et l’absence de delta des
migrations et du dossier. Le premier lancement des gates rend 124
avant l’invitation Cargo. Le processus `cat` du banc attend une écriture
du système invité. ROOT vérifie ensuite le conteneur inactif, le SHA et
le renderer lisibles. Un seul contrôle groupé reprend formatage, tests
socket, migrations et Clippy sous le même verrou du cache. Le journal
du premier lancement reste conservé pendant la reprise.

Le contrôle regroupé rend 0 dans Docker Linux ARM64, réseau `none`,
sur `83083e5`. Quatre cas socket et sept migrations réussissent,
zéro échec ou ignoré. Rustfmt et Clippy strict sont verts. Les commandes
réunies sous le même verrou sont les suivantes.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc --test t_f010_list_worktrees_ipc --test t_f001_005_idempotency_and_revisions
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-protocol -p unleash-store --lib --test t_f009_discovery_receipt_ipc --test t_f002_005_migrations -- -D warnings
```

ROOT avance `goal/g0005-m4` par fast-forward et vérifie l’arbre exact
`30d22d9ed7ab4a09f1270a177da7f2b8b8a7a2d9`. La branche
`work-intent-integration` est retirée sans force. Le checkout revient
propre sur le parcours long `discovery-producer-port@1524547`, conservé
pour la suite, et `/root/m2_standards_c2` repère le port `DiscoverResources`
dans le WIP initial en lecture seule.

Les deux journaux de cette campagne exacte sont retirés après fin
d’usage et inscription des résultats, 5 804 octets logiques. Les
journaux `1524547` et du scénario long restent disponibles pour
qualifier le prochain raccord.

Le premier raccord `DiscoverResources` lit l’intention dans le projet
exact puis visite son registre. Même un résultat vide exige une visite
datée et persistée avec le reçu. `/root/m2_standards_c2` reprend
l’écriture du témoin seul dans `discovery-producer-port@1524547`.
Le parcours long reste intact et la prochaine migration n’est pas
encore attribuée. Le numéro sera affecté lors du port de la table seule.

### 26 novembre — Inventaire transactionnel des reçus A1

ROOT relève les effets du noyau et de la maintenance sur `f7c7a11e`. `/root/m2_v021_spec` vérifie en parallèle les producteurs des missions, agents, terminaux et modèles. `/root/m3_run_path` vérifie les ajouts propres à `8db0871`, `4722c4f` et `5a19f51`. Le contrôle statique rapproche les 23 verbes routés sur M2 avec les lignes de l’inventaire, plus la restauration hors ligne. Sept commandes synchrones proposent encore `Accepted`. Pour `SetProviderProfile`, le Store impose en outre cet état. `AssignTask` engage la mise en file et demande de confirmer sur la tête cascadée où s’arrête l’effet du contrat.

Le digest v2 ne dépend pas de l’état proposé du reçu. Le rejeu relit la réponse d’origine avant la mutation. Le prochain essai A1 réutilise le parcours IPC de projet pour les nouveaux reçus, la fixture Store `t_f002_004_idempotency_lineage` pour l’ancien `Accepted` et les sélections de sauvegarde, purge et arrêt pour la continuation après commit. Le statut des contrôles reste `not_run` sur la tête à composer. Inventaire et oracles (`../../../evidence/g0005-m4/a1-receipt-inventory-20261126/README.md`)

`/root/m2_v021_standards` valide indépendamment les sept corrections, les états incomplets de F006/F009, la réserve `AssignTask` et la conservation de l’ancien reçu avec ses gardes. ROOT vérifie également la condition d’affichage dans le formulaire de profil local sur M2 et M3. Elle traite déjà les deux états du reçu. L’inventaire et sa revue restent des preuves statiques.

### 27 novembre — Visite du registre projet F009

`/root/m2_standards_c2` remet le témoin autonome dans
`c106dbaa39ae42ec12ad83c18cea0d404061d531`, sur
`task/g0005-m4/discovery-producer-port`, checkout
`g0003-m2-npm-advisories`. Le parcours long et le témoin de déclaration
gardent leurs oracles. Dans le banc `3ddb8d3869d9`, Linux ARM64
sans réseau, le test atteint le socket après les déclarations puis
`DiscoverResources` reçoit `InvalidArgument` pour type inconnu.
Zéro réussite, un échec, deux filtrés, terminal 101.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc t_f009_005_records_the_visited_empty_project_registry -- --exact
```

Le même auteur reprend le producteur de l’observation et du reçu.
V027 est attribuée à la seule table `discovery_queries`. Une réponse
vide avec couverture complète doit venir d’une visite SQLite réelle du
registre technique du projet dans la transaction. Les domaines non
couverts demandent un refus explicite. Le prochain raccord du parcours
long est la lecture du reçu en ligne 181 avant la décision de discovery.

`e03b9800e8438a7558744f70d0677859b3ff9364` passe les témoins du
registre vide et de la déclaration sur le socket, 2 réussites,
un filtré, ainsi que sept migrations V021–V027, sans échec ni ignoré.
Le parcours long avance jusqu’à la ligne 181. `GetCommandReceipt`
cherche encore un reçu d’acquisition terminal pour cette commande
et rend `NotFoundOrHidden`. Le long rend 101, zéro réussite.
Rustfmt rend 1. Clippy strict relève des noms courts dans le calcul
de révision du registre.

Les deux revues confirment le contrôle de l’intention et la vraie
visite SQLite dans la transaction du reçu. La provenance doit
conserver les révisions de portée réellement lues. La preuve de
refus sur un registre de fixture renseigné doit vérifier zéro page,
reçu ou événement de recherche. L’auteur porte le produit et le
témoin isolé dans `task/g0005-m4/discovery-observation-port` sur le
jalon `83083e5`. La branche et le scénario long source restent en place.

Le port `96f37cf` conserve les révisions du projet, de l’intention
et de la mission éventuelle, le principal actif et la lignée.
Deux témoins socket, sept migrations et Clippy passent. Le
nouveau cas du registre renseigné panique dans l’accès synchrone
au Store depuis Tokio. Rustfmt relève aussi le premier arrêt
du daemon. `57358db14f600a4c59936d689d699fda71cb219b` déporte
les accès de fixture. L’insertion se termine entre l’arrêt et
le redémarrage. La dernière lecture vérifie une entrée de
registre et zéro page, reçu ou événement après le refus.

Les revues indépendantes de `/root/m3_report_cas_spec` et
`/root/m3_report_cas_standards` acceptent le producteur et la
migration. Le banc `3ddb8d3869d9`, Linux ARM64 sans réseau,
rend terminal 0 sur `57358db`. Trois cas F009 sur socket,
deux cas F010 et sept migrations passent, sans échec ni ignoré.
Rustfmt et Clippy strict passent.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-protocol -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc --test t_f010_list_worktrees_ipc
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-protocol -p unleash-store --lib --test t_f009_discovery_receipt_ipc --test t_f002_005_migrations -- -D warnings
```

ROOT compose sur `goal/g0005-m4@85c7a11be7aadbfa8ddb5827754fbcf7dc95970e`,
arbre identique `3d8c95e01b812cf7dc6b018beb2276838c9d4c6a`.
Le lecteur de reçu et la décision doivent établir et vérifier
la provenance des ACL. Cette tranche conserve les révisions
effectivement présentes et l’identité du principal.

### 27 novembre — Relève de la relecture F009

La branche intégrée `task/g0005-m4/discovery-observation-port` a
été supprimée. ROOT a vérifié l’état propre du checkout sur le
scénario long `e03b980` avant de reprendre le même checkout
`.claude/worktrees/g0003-m2-npm-advisories` sur
`task/g0005-m4/discovery-page-read@85c7a11`. Le scénario long reste
sur sa branche.

`/root/m2_standards_c2`, Codex2 Sol 6.2 Max, parent `/root`, a
livré `75b49906fc92435c26aad4b6bc9030308a39834a`. Le témoin
demande la page du registre visité après redémarrage avec la
référence du reçu. Le watermark doit couvrir le curseur du reçu
dans le même flux. Le routeur actuel renvoie `NotFoundOrHidden`
dans le scénario long. ROOT qualifie le témoin puis le raccord
sur le socket de fixture. Une révocation pendant la même session
requiert une source de droits relue à chaque appel.

Dans le banc `3ddb8d3869d9` sur le SHA exact, le test fait son
redémarrage et la première lecture rend `NotFoundOrHidden`.
Zéro réussite, un échec, trois filtrés, terminal 101. Le même
agent raccorde la lecture Store/IPC sur ce témoin. Les deux
journaux bruts `96f37cf` et `57358db` sont retirés après
acceptation du producteur, soit 28 619 octets. Les sorties du
scénario long et de cette nouvelle lecture restent au pack.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc t_f009_005_reads_the_committed_discovery_page_after_restart -- --exact
```

### 27 novembre — Relecture F009 intégrée à M4

`9f6505ad` rend la page engagée depuis le snapshot SQLite qui
produit le watermark. Le projet, le propriétaire actif, l’intention
et les références de commande, reçu et événement doivent concorder.
La page reste indépendante du corps du reçu. Les 13 essais passent.
Rustfmt signale deux hunks et Clippy relève 101 lignes dans
`query_command_receipt`. `/root/m2_standards_c2` traite ces écarts
en `b93ab48ff576d72bf1d1b6da320c52b66c30ffbb`. La lecture normale
sans référence garde son erreur d’expiration et sa réponse sans
watermark. Les deux revues acceptent le premier delta et Spec
confirme la conservation des réponses au dernier changement.

Le banc `3ddb8d3869d9`, Linux ARM64 sans réseau, passe quatre cas
F009, deux F010, un cas de projection M1 et sept migrations sur
le SHA final. Zéro échec, zéro ignoré. Rustfmt et Clippy strict
rendent 0. La page relue après redémarrage est entière, le curseur
couvre le reçu causal et une référence mal formée rend `InvalidArgument`.

```sh
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc --test t_f010_list_worktrees_ipc --test t_m1_projections_ipc
cargo +1.94.1 test --locked --offline -p unleash-store --test t_f002_005_migrations
cargo +1.94.1 clippy --locked --offline -p unleash-daemon -p unleash-store --lib --test t_f009_discovery_receipt_ipc -- -D warnings
```

ROOT intègre en `goal/g0005-m4@5a1835f714e06765e4dc69787ce7786618da3a17`,
avec l’arbre testé `74b5de94181355d13dba65bc70ef50e4f9aa335f`.
La lecture revalide le principal actif et la portée déjà connue
de la session. La preuve d’une révocation pendant cette session
requiert la révision des droits. `RecordDiscoveryDecision`, la
rétention et l’expiration du curseur restent ouverts.

La branche `task/g0005-m4/discovery-page-read` est supprimée
après contrôle de son ascendance et le checkout est rendu propre
au scénario long `discovery-producer-port@e03b980`. Les trois
journaux de relecture sont retirés après consignation et dernier
usage, soit 15 867 octets logiques. Le journal du scénario long
reste dans son pack pour le prochain raccord.

### 27 novembre — Conditions de la décision F009

`/root/m3_report_cas_standards` a relu `5a1835f` et le scénario
long `e03b980`. La décision nominale suivante est le choix humain
de créer dans le registre vide réellement visité. L’oracle porte
sur un reçu Completed, les octets canoniques qui citent ce reçu,
un seul événement de décision et le rejeu exact après redémarrage.
Le producteur et la lecture de page sont déjà qualifiés.

Le témoin positif doit observer une révision des droits produite
par leur autorité puis revérifiée par le writer. La révision du
projet, celle de l’intention et le hash du catalogue conservent
leurs sens propres. Il reste à lier l’identifiant de reçu réservé
par le serveur au CAS puis au commit idempotent. Le défaut de
provenance doit laisser la décision et ses ressources intactes.
Le scénario long et sa branche sont conservés. Aucun essai de
décision n’a été lancé pour cette relève.

### 27 novembre — Premier témoin de l’adoption F010

L’inspecteur utilisé par `ListWorktrees` connaît la branche
checkout et les réservations de rebase ou bisect. Le port
privé d’adoption conditionnelle reste à construire.

ROOT emprunte `.claude/worktrees/g0003-m2-npm-advisories` sur
`task/g0005-m4/f010-adoption-preconditions@5a1835f`. La ref F009
`discovery-producer-port@e03b980` reste disponible. Sur Codex2,
`/root/m3_report_cas_standards`, parent `/root`, prépare le témoin
test seul dans une fixture Git isolée. La cible checkout doit
conserver ref, HEAD, index et fichier dirty octet pour octet.
La cible avancée entre observation et compare-and-swap conserve
son nouvel OID. Le dossier et les changements d’autres travaux
restent hors périmètre. ROOT exécute le témoin dans Docker.

`03f5752a080aa72f0d6a13b9eff8235e6082c163` fige les deux cas dans
le module de test privé du daemon. Le second vérifie aussi que
le CAS réussit lorsqu’il reçoit l’OID courant de la fixture.
L’auteur rend l’écriture. Le banc `3ddb8d3869d9` reçoit les
sources hors réseau. ROOT doit encore observer le premier rouge
sur le port absent avant l’implémentation. Aucun cas F010-006
n’est déclaré validé.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib t_f010_006_
```

La revue Standards accepte les deux oracles. Le banc sort à
101 sur E0432, port `crate::git_ref_adoption` absent, avec trois
E0282 consécutifs et zéro cas exécuté. L’auteur reprend le port
interne dans le même checkout. La lease durable, l’observation
d’effet et le contrôle de concurrence gardent leurs preuves.

`b56d8d3` ajoute l’adaptateur privé de la fixture. Les deux
cas sont verts et Rustfmt signale le formatage. Standards
accepte les deux oracles. Le candidat formaté
`b332ae3e57684018299daac22be4df3e10482981` passe les deux cas et
Rustfmt dans le même banc `3ddb8d3869d9`, Linux ARM64 hors réseau.
Zéro échec, zéro ignoré, 64 filtrés. Il reste dans sa branche de
tâche pour le raccord d’autorité. Le refus d’un inventaire incomplet
protège le CAS. L’identification d’une branche réservée par rebase
ou bisect et la réobservation après un checkout concurrent sont
encore ouvertes.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib t_f010_006_
```

La relève de raccord repère `PrepareIntegration` puis
`PublishIntegration` pour une cible résolue et un plan épinglé.
Le premier essai durable doit réutiliser la lease `git_ref`,
lier le dispatch à l’intention et réobserver la cible après le
CAS. La projection broker générique refuse actuellement un
motif d’issue inconnue. Le prochain témoin doit retrouver après
réouverture cette issue et la même lease, avec un seul dispatch
et aucune intégration déclarée observée. La revue se limite à
la lecture du code et des contrats.

### 27 novembre — Issue inconnue au journal Git

`/root/m3_report_cas_standards` (Codex2, parent
`01a1eeb2-a996-7291-9f6d-1e99f6534683`) reprend seul l’écriture de
`broker_journal_sqlite_tests.rs` dans le checkout propre
`.claude/worktrees/g0003-m2-npm-advisories`, branche
`task/g0005-m4/f010-adoption-preconditions@b332ae3`.
Le premier témoin injecte une issue d’observation indéterminée après un
dispatch synthétique et contrôle sa relecture dans la base SQLite rouverte.
Il exige un seul dispatch et aucun effet observé. Le test n’exécute aucune
commande Git de mutation. ROOT vérifiera
`cargo test --locked --offline -p unleash-daemon --lib t_f010_009_persists_git_observation_unknown_after_reopen`
en Docker hors réseau. Preuves en `.claude/evidence/g0005-m4/nov27-git-observation/`.
La phase rouge rend le checkout à ROOT pour qualification. Le retrait
suit l’intégration et le dernier usage.

Le transfert de `0c8a7d5` sur `3ddb8d3869d9`, label
`f009-contract-nov27`, est confirmé. L’essai rend 101 sur
`E0308` dans la fixture. `allowed_roots` attend un `Vec<PathBuf>`.
Le témoin n’a pas atteint l’oracle. Le même agent corrige le type
avant la prochaine exécution. Le journal est `nov27-git-observation/red.log`.

### 28 novembre — Rouge métier de l’observation Git

Le témoin corrigé `5189a7e` exécute un cas dans Docker, code 101.
Après la réouverture, l’action et son dispatch sont présents mais
`observation:1` manque. Ce résultat est conservé dans
`nov27-git-observation/red-assertion.log`. Le même agent raccorde la
projection du reçu `outcome_unknown` pour un unique GitRef, sans
copier le texte de l’exécuteur ni certifier un effet.

En lecture seule, `/root/m2_standards_c2` (Codex2, parent `/root`)
confirme sur `5a1835f` que le reçu de découverte relit le propriétaire,
le lien causal et la page. Il manque la révision du droit
projet–principal. Le premier témoin doit retirer le seul droit sur
le projet et conserver le principal actif. La relecture après reprise
doit alors refuser la page sans modifier le reçu ou la preuve initiale.
La garde IPC actuelle n’établit pas cette propriété durable. Aucun
essai F009 dans cette revue.

Le correctif F010 `3fff5e8` conserve le reçu sans motif libre pour
un GitRef unique, sans digest de sortie ni référence d’audit. Le
checkout est rendu à ROOT. Le banc exécute la suite
`cargo test --locked --offline -p unleash-daemon --lib broker_journal`,
Rustfmt et Clippy all-targets. `/root/m2_spec_c2` et
`/root/m2_standards_c2` relisent en parallèle les deux fichiers de
ce SHA. Les tests de la lease et du véritable effet Git sont hors
de cette tranche.

Les revues Spec et Standards confirment la projection fermée.
Les neuf tests et Rustfmt réussissent sur `1f3f7b6`. Clippy
all-targets signale deux échappements NUL de fixture. Le commit
`9b50cba` préserve les octets en écrivant `\x00`. L’export
interrompu pendant la coupure SMB est terminal 138. Après la reprise
Git, la tentative exacte échoue avant test en créant
`/work/src-f009-contract-nov27.keep` dans Docker. Le candidat final
reste `not_run`. Le banc de reprise devra vérifier
`broker_journal`, `gitlink_scan_follows_record_boundaries_across_chunks`,
Rustfmt et Clippy all-targets.

### 28 novembre — Liaison du plan et de la lease F010

`/root/m4_pagination_verify_c2` relit `9b50cba`. Le Store sait
acquérir une lease et valider son fence. Le plan durable et révisionné
qui porte la cible d’adoption, ses préconditions et la lease reste à
ajouter. Le prochain test SQLite part du même plan. Lease indisponible,
il conserve la révision et observe zéro intention et zéro dispatch.
Lease correspondante, il observe une intention unique avec la même
référence et le même curseur au rejeu. Ce témoin utilise le writer
avant l’appel Git. La modification du contrat et la prochaine
migration attendent la composition des migrations déjà ouvertes.
Formatage de 9b50cba (`../../../evidence/g0005-m4/nov27-git-observation/9b50cba-fmt-tmpfs.log`)

Clôture d’une ref F009. `task/g0005-m4/discovery-producer-socket@5a19f51`
est ancêtre de `goal/g0005-m4@5a1835f` et sans checkout enregistré.
La tranche producteur est qualifiée dans le même journal.
ROOT supprime cette seule branche avec `git branch -d` et confirme
l’absence de la ref. Aucun worktree à retirer pour cette branche.

### 28 novembre — Observation durable Git qualifiée

Le banc Docker remis en service exécute les neuf cas
`broker_journal` sur `9b50cba`. Ils passent. Le témoin séparé
`gitlink_scan_follows_record_boundaries_across_chunks` échoue
sur l’assertion du cas positif. Les deux fragments reconstituent
un mode Git d’un caractère trop long.

ROOT affecte `/root/m4_pagination_verify_c2`, Codex2, parent
`/root`, au seul témoin dans `.claude/worktrees/g0003-m2-npm-advisories`,
branche `task/g0005-m4/f010-adoption-preconditions`, base `9b50cba`.
`eb280e1619707e27237b085926bfd3f0ab0bbcfb` rétablit le mode
Git `160000` dans les deux fragments et préserve la coupure
ainsi que les assertions. Le code d’adoption est identique
au candidat `b332ae3` déjà qualifié. ROOT rejoue le journal
et le témoin déterministe dans le banc Linux ARM64.

```sh
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib broker_journal
cargo +1.94.1 test --locked --offline -p unleash-daemon --lib git_inspector::tests::gitlink_scan_follows_record_boundaries_across_chunks -- --exact
cargo +1.94.1 clippy --locked --offline -p unleash-daemon --all-targets --all-features -- -D warnings
```

Sur `eb280e1`, 10 cas passent, zéro échec et zéro ignoré.
Rustfmt et Clippy strict terminent à 0. ROOT intègre
`80349097935fc2b54a2044a2b6bbaa854c32b8aa` sur M4, avec l’arbre
identique `843eeccc3cd07a7bf9b08cebb49d21311162b2e8`.
La lease durable, le raccord de l’adoption et l’observation
de l’effet Git gardent leurs propres critères.

ROOT retire la ref intégrée `f010-adoption-preconditions` après
bascule du checkout sur M4. Les absences de la ref, des deux
journaux acceptés (10 102 octets logiques) et de la source Docker
(17 704 Kio) sont vérifiées.

### 28 novembre — Vérification du lien plan et lease F010

`/root/m4_pagination_verify_c2`, Codex2 Sol 6.2 Max,
parent ROOT `01a1eeb2-a996-7291-9f6d-1e99f6534683`,
confirme sur `80349097935fc2b54a2044a2b6bbaa854c32b8aa`
que le nouveau writer doit engager le plan avec
sa lease `git_ref` et la première intention
`Authorizing` dans la même transaction. Le fence
monotone vérifie la clé dépôt/ref et reste distinct
du fence de contrôle du broker, qui attend zéro.
Le premier témoin Store doit conserver le plan
et zéro intention quand la lease est détenue par
un autre, puis relire la même intention et le
même curseur au rejeu avec la lease correcte.
La relecture existante passe par `inspect_broker_action`.
Aucun code ou test de ce lot n’a été exécuté.

### 28 novembre — Témoin socket de la décision F009

ROOT réutilise le checkout M4 propre
`.claude/worktrees/g0003-m2-npm-advisories` depuis
`80349097935fc2b54a2044a2b6bbaa854c32b8aa`.
Le jalon conserve cette référence. La branche
`task/g0005-m4/f009-discovery-decision-ipc` est
attribuée à Sol `/root/m3_recovery_entry_spec`,
`01a221f9-9100-7123-b82c-b15f1ee82c7d`, parent ROOT,
Codex2. Son seul fichier en écriture est
`t_f009_discovery_receipt_ipc.rs`.

Le témoin reprend le registre vide réellement visité,
son identifiant de recherche et sa révision de catalogue.
Il exige que `RecordDiscoveryDecision` engage un reçu
et le retrouve à l’identique après réouverture. ROOT
exécutera le filtre exact dans Docker sur le pack
`f009-discovery-decision-20261128`. La provenance des
droits et le reçu CAS restent des critères du raccord.
Le checkout reviendra à M4 après qualification.

Sol remet `52f853f53d669466ece5a98010faa51542b54777`,
seul le fichier de tests change. Le prévol du
bundle confirme trois empreintes identiques. Le
premier lancement utilise le cache MySQL de M3
et échoue avant compilation sur `url` verrouillé
à 2.5.8 par M4. ROOT sélectionne le cache hors
ligne de M4 et le même filtre atteint le socket.

```sh
cargo +1.94.1 test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc t_f009_009_records_and_replays_a_creation_decision -- --exact
```

Linux ARM64 en Docker hors réseau. La fixture
obtient la page durable du registre réellement
visité. La commande de décision rend ensuite
`InvalidArgument`, « Type de commande inconnu ou
non supporté ». Un cas exécuté, un échec attendu,
zéro ignoré, 0,19 s, terminal 101. Relevé
`docker-f009-decision-ipc-baseline-cache.log`.

ROOT conserve le témoin et affecte au même agent
la localisation du port qui doit fournir la révision
durable des droits. La dérivation de l’origine et
de la cause, l’atomicité du reçu CAS et la relecture
du journal gardent leurs propres critères.

La première lecture de Sol sur `52f853f` trouve
le principal résolu dans la session. Le handler de
recherche transmet son identifiant au Store. V027
retient la révision du projet associée à la visite.
Ce champ a sa propre sémantique de portée. Sol
vérifie quel producteur pourrait fournir la
révision des droits distincte avant de choisir
le port du writer.

Sol identifie les révisions de `subject_suspensions`
comme source durable pour les observations de portée
globale et projet de cet acteur. L’archive de la
visite gardera aussi la révision du projet. Le ticket
de décision relira les deux à partir du Store.
Les recherches historiques sans observation exigent
une nouvelle visite avant décision.

Le même agent prépare
`t_f009_005_retains_actor_access_observation_for_a_discovery_query`
dans son fichier de tests exclusif sur la base
`52f853f`. La fixture Store rétablit l’acteur avant
que le daemon accepte la recherche ordinaire. Le test
vérifie l’observation immuable de ses révisions de
suspension, sans stocker de motif. ROOT attend le
rouge sur l’absence de cette observation après une
visite réussie. La migration prévue est V029 après
composition avec V028 de M3.

Sol remet `f6677ebe41646efc403d179f03c8b8f7c4120b78`.
Dans Docker, Linux ARM64 et Rust 1.94.1, le filtre
`t_f009_005_retains_actor_access_observation_for_a_discovery_query`
obtient la page, puis SQLite rend
`no such table: discovery_query_access_observations`.
Un cas exécuté, un échec attendu, zéro ignoré,
0,27 s, terminal 101. Les trois empreintes du
renderer sont confirmées. Relevé
`docker-f009-access-observation-red.log`.

### 28 novembre — Composition M3 et M4

Le calcul de fusion signale neuf chemins en conflit
entre M4 et M3. Ils concernent les contrats F006,
le dossier documentaire, les ports daemon et Store
et le registre de migrations SQLite. Les branches
canoniques restent à `8034909` et `8c77a67`.

ROOT emprunte le checkout propre
`.claude/worktrees/g0008-m7-source-license-spdx`.
La branche M7 reste à `d184e1b2`.
Astra 6.2 Max `/root/m2_admission_compatibility`
(`01a221ef-353f-74a3-a089-1e84e2217f15`, parent
ROOT, Codex2) reçoit la branche privée
`task/g0005-m4/m3-composition-base`. Le commit de
composition doit avoir pour parents exacts
`80349097935fc2b54a2044a2b6bbaa854c32b8aa` puis
`8c77a67e0e40075c1154536ca9e1c15827d4c3c3`.
Il doit préserver les ports des deux jalons et
les migrations V026, V027 et V028. ROOT exécutera
les migrations et les suites daemon concernées
dans Docker avant de déplacer la branche M4.

Astra remet `d14270728d4a6c76f11ef404ce8b2e82461b14b9`
(arbre `3ef9234c11b648af3a2bb043e1b1230d0b24b150`),
checkout propre et écriture libérée. ROOT relit
les deux parents exacts et les deux `diff --check`
réussis. Le validateur hors ligne de l’agent rend
zéro erreur et zéro avertissement sur 433 fichiers
et 452 sommes. Spec reprend la lecture du delta de
composition sur le même SHA. ROOT transfère cet arbre
au banc pour les migrations et les tests daemon
F005, F006, F009 et F010, dans le pack
`m3-composition-20261128`.

ROOT porte les deux témoins F009 sans conflit sur
`task/g0005-m4/f009-access-observation@1684d6c` dans
le checkout prêté de `g0003-m2-npm-advisories`.
Sol reprend l’écriture des trois fichiers Store
du raccord V029 depuis ce SHA. La prochaine preuve
est une seule observation canonique pour la visite
dans la transaction existante, avec deux révisions
sur le témoin. La commande de décision garde son
propre témoin.

Spec accepte les trois blobs de migration et les
ports cumulés. Sur `d142707`, Docker rend sept
migrations réussies. F005 rend dix réussites et
un échec, suite arrêtée après une notification TUI
`Lineage` avant la réponse attendue. Un lancement
indépendant rend sept cas de publication F006,
quatre F009 et deux F010 réussis, et Rustfmt passe.
Dans la suite brouillon F006, trois réussites et
six échecs au helper de création du projet. La
composition rend `Completed` selon A1. Le helper
de M3 attend encore `Accepted`. Relevés
`docker-store-and-ipc.log` et
`docker-f006-f009-f010-and-rustfmt.log`.

Astra corrige uniquement les fixtures. `8a9febb`
attend le reçu exact et conserve la lecture du
projet. Sur `5d1f88f`, la fixture F005 exige
`Lineage` après `Connected`, compare la lignée
du client reconnecté et applique la notification
avant la navigation. Standards confirme l’ordre du
canal et l’identité de ces chemins sur M3.
ROOT réserve les 20 cas F005 et F006 brouillons
dans Docker sur `5d1f88f`.

Sol remet `164e650741b60a5409946234be8d110f7a3f0efe`
sur la branche F009. Les trois fichiers Store
conservent les révisions globales et projet dans
une relation 1:1 V029 et dans la même transaction
que la page, l’événement et le reçu. Une lecture
historique garde la voie V027. Le diff check passe.
ROOT garde les essais exacts socket et migrations
à exécuter et le writer de la décision ouvert.

Sur `5d1f88f2f28b8917458fa1840f8adfd4887f2a74`,
`t_f005_create_run_ipc` passe ses onze cas en 4,79 s
et `t_f006_workflow_draft_ipc` ses neuf cas en
2,81 s, zéro échec ni ignoré. Rustfmt daemon et
Clippy strict des deux cibles passent. Linux ARM64,
Docker hors réseau et Rust 1.94.1. Seuls leurs deux
fichiers de fixture diffèrent du candidat précédent.
Les preuves des sept migrations et treize autres
cas IPC gardent leurs entrées. La revue Spec avait
confirmé les trois blobs SQL et les ports cumulés.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-store --test t_f002_005_migrations -- --test-threads=1
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml --no-fail-fast -p unleash-daemon --test t_f006_workflow_draft_ipc --test t_f006_publish_workflow_ipc --test t_f009_discovery_receipt_ipc --test t_f010_list_worktrees_ipc -- --test-threads=1
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml --no-fail-fast -p unleash-daemon --test t_f005_create_run_ipc --test t_f006_workflow_draft_ipc -- --test-threads=1
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --test t_f005_create_run_ipc --test t_f006_workflow_draft_ipc -- -D warnings
```

Terminal final 0. Empreintes des trois relevés
de composition dans leur ordre d’exécution.
`c7b7ada334c1e844491fe44f0c4c35e112a57f99c22b13360f560baef811e1a4`,
`14425bffd3e55ce74d4f893219760c83495b382ab7f257aa897e2115e5af7698`,
`1dd08ee8a99b7f2873d43f97d00cb78c45ecd471929d507d7b13ea4879090d4d`.
ROOT intègre en avance rapide sur `goal/g0005-m4`
et vérifie l’arbre `4866ba78c328b3a5ce0a478138bebc3fdd450969`.
La branche de composition est retirée.
ROOT rend le checkout propre à M7 sur `d184e1b2`.
Les trois relevés sont retirés après compaction
(39 936 octets alloués), ainsi que les deux
snapshots Docker (38 320 Kio alloués).

Le cas F009 V029 est porté sur la base M4
qualifiée en `84df6fc4ccba2a9668b032881e8f961510dd719b`.
Les trois sources Store du candidat `164e650`
restent identiques. Spec et Standards ont confirmé
l’atomicité, le périmètre des révisions, la lecture
historique V027 et la relation additive.
ROOT lance les migrations et les cas de découverte
sur cet arbre dans Docker. Le test de décision,
rouge attendu avant son implémentation, est exclu
de cette campagne V029 et reste au suivi.

#### Qualification V029 sur la base M4

Sur `84df6fc`, les cinq cas de découverte passent,
dont l’observation V029 après la recherche sur le
socket. Zéro échec ni ignoré, un cas de décision
filtré, 1,13 s. Sur la suite de migrations, six cas
passent et un échoue à la ligne 843. Le registre
contient V029 appliquée avec sa sauvegarde V021.
L’oracle attend encore V022 à V028. Rustfmt relève
un bloc dans le test de découverte. Clippy strict
relève neuf indexations dans le témoin de décision.
Terminal global 1, Linux ARM64 dans Docker hors
réseau, Rust 1.94.1. Relevé
`docker-f009-v029-and-migrations.log`.

ROOT réaffecte le même Sol
`01a221f9-9100-7123-b82c-b15f1ee82c7d`, parent ROOT
sur Codex2, à deux seuls fichiers de tests. Étendre
l’oracle de l’ordre, du statut, de la sauvegarde et
des checksums jusqu’à V029 et vérifier la table
vide à la migration historique. Corriger les
accès JSON avec les assertions existantes. ROOT
rejouera les sept migrations, les cinq cas de
découverte et les contrôles Rust dans Docker.

Sol livre `dc870b85ae208a1823c38df6f46f6044c1081c1d`.
Sept migrations et cinq cas de découverte passent,
zéro échec et zéro ignoré, un témoin de décision
filtré. Clippy strict des deux cibles passe. La
campagne retourne 1 pour le formatage des deux
fichiers de tests. ROOT applique uniquement
Rustfmt dans Docker et engage `e5a069a`. Les deux
empreintes source correspondent aux fichiers
formatés dans le banc, où Rustfmt retourne 0.
Relevés `docker-f009-v029-fixture-fixes.log`
et `docker-f009-v029-fmt-exact.log`.

#### Raccord de la décision au reçu

Spec confirme que la visite projet vide permet le
nominal `pre_creation/create/new` avec références de
source vides et couverture réelle V029. Le reçu
commun de cette décision doit fournir la cause
attestée pour l’objet immuable. ROOT retient une
première règle serveur versionnée
`discovery-policy:project-registry-pre-creation@1`,
avec 300 000 ms de bornage depuis l’observation de
source et un plafonnement aux autres échéances
applicables. Ce choix est celui du premier profil
du registre local. Le commit doit revalider cette
règle et la portée à partir du Store.

Sol reprend à `e5a069a` sur la même branche et
le même checkout. V030 est réservée au reçu F009.
La préparation résout les deux identifiants côté
Store puis calcule les octets canoniques et le
digest. Le verdict de rejeu précède la préparation
CAS. La transaction engage le reçu immuable, la
référence vivante et son événement dans la
même lignée. ROOT qualifiera le témoin de socket
et la preuve liée après réouverture.

Le mandat inclut le prolongement de l’oracle de
migration V021 jusqu’à V030. Le témoin conserve la
ligne V029, la sauvegarde et les checksums avant
de vérifier la version active V030.

Sol livre `a5c5b3fb683b953591da2ee013a6c3fc89fcccff`,
checkout propre et libéré. `git diff --check HEAD^ HEAD`
rend 0. Le témoin relit après redémarrage la
décision, son unique événement, la cause, les
octets RFC 8785, leur digest et leur référence
vivante. Le contrôle unitaire teste aussi les
bornes de l’intention et de l’observation. ROOT
lance la campagne Docker et les deux revues
indépendantes sur ce SHA exact.

Le 28 novembre, la campagne s’arrête en
compilation sur l’import inutilisé `Revision`
dans `discovery/decision.rs`. Aucun des témoins
V030 ne s’exécute. Rustfmt relève aussi des
écarts dans les fichiers touchés. Terminal 1,
`docker-f009-v030-socket-and-migrations.log`.

Les revues signalent deux incompatibilités de
contrat et un ordre de garde à corriger. V002
possède déjà `discovery_receipts` avec une clé
référencée par `registry_versions`. V030 doit
ajouter un détail lié en préservant ces lignes
et clés. Une preuve de catalogue devenue
périmée doit rendre `RECEIPT_STALE`. En mode
de récupération en lecture seule, la garde
doit précéder la préparation de l’objet et
suivre la recherche d’un reçu déjà engagé.
Sol reprend ces points, l’import et l’oracle
du curseur. ROOT reprend la campagne à la
remise, sur le même pack.

`b1e7ef7e0fc54174c35fa05b6f30bc18c688f258`
conserve la table historique et son lien depuis
`registry_versions`. Spec valide le refus typé
et le curseur causal avec un événement intercalé.
Standards confirme la migration. Il identifie
encore la possibilité d’un passage en lecture
seule entre la relecture et le pin. Sol reprend
la garde de mode et lignée dans la transaction
de préparation du pin.

En Docker Linux ARM64, Rust 1.94.1, sur ce SHA,
sept migrations réussissent, sept cas socket
réussissent dont la décision, son rejeu et le
catalogue devenu périmé, et le test unitaire de
fraîcheur réussit. Zéro échec et zéro ignoré dans
ces sélections. Clippy strict passe. Rustfmt relève
des différences sur les fichiers du lot et fait
rendre 1 à la campagne entière. Relevé
`docker-f009-v030-preserved-legacy.log`. Les
observations de cette campagne gardent ce SHA.

#### Garde de préparation du reçu V030

Le témoin `d3f1c17209726d5c75e4d2d8c129691f28e5a831`
fait passer le Store en lecture seule entre la
lecture initiale et la préparation du pin. Docker
reproduit le défaut, un pin et un objet subsistent.
Le cas échoue, terminal 101, relevé
`docker-f009-v030-readonly-pin-red.log`.
Sur `3adb8cfc554da85789f95f7a52340606dc1aaeac`, la
même transaction `BEGIN IMMEDIATE` valide mode et
lignée avant de préparer l’objet. Standards donne GO
sur la garde et la conservation du rejeu engagé.

En Docker, après formatage déterministe inclus dans
`5f4fb269ae7eea409a88fd40e5df1fd664c14bf5`, sept
migrations, sept cas socket, un cas de fraîcheur et
le passage en lecture seule réussissent, zéro échec ou
ignoré. Le dernier cas observe zéro pin, objet, reçu
ou événement de décision. Rustfmt et rustdoc passent.
Clippy bloque sur quatre diagnostics du nouveau
témoin. ROOT y applique une correction limitée à la
fixture et décrit dans les spécifications la politique
du registre projet, sa fraîcheur et la migration V030.
Relevé `docker-f009-v030-reviewed-and-formatted.log`
dans `.claude/evidence/g0005-m4/f009-discovery-decision-20261128/`.

Le paquet de `fe5331d86fe5cf3e65f21e365688e3a330ed1050`
décrit les gardes de V030, avec manifest généré pour
433 fichiers et 452 sommes. Le validateur hors ligne
rend 0 erreur et 0 avertissement. ROOT intègre dans
ce commit le seul delta de fixture après Rustfmt.

ROOT compose sur la branche du candidat en
`466d14fb00048b96166d6c940b9c1fd9dff3a48d`, parents
`fe5331d` et `a805b6a`, arbre
`28803ca166fbc300f2236f0c51165875db5699b9`. La base
commune est `8c77a67`. Les 75 chemins F009/M4 et
les 12 chemins M3 modifiés depuis cette base sont
disjoints. Fusion propre, `git diff --check` à 0
face aux deux parents. Le jalon reste à `5d1f88f`
pendant les vérifications de migrations, socket,
garde de préparation, worker et lints de l’arbre
composé dans Docker.

#### Décision V030 intégrée à M4

ROOT intègre `2bd709e32761132ca63061bc9480930e5c758b45`,
arbre `564453ebe0a480203b6cc8d7bcdfeeb9d6493224`,
par avance rapide de `goal/g0005-m4` depuis `5d1f88f`.
Le checkout du candidat est propre au terminal 0.
Le lot rend une décision nominale durable, les octets
du reçu et le même curseur causal au rejeu après
réouverture. La migration conserve la table V002 et les
liens du registre. La course de passage en lecture seule
ne prépare aucun objet ni pin. La reprise du dossier
confirme 0 erreur, 0 avertissement sur les mêmes entrées
de paquet que `fe5331d`.

Le 28 novembre 2026, ROOT vérifie `466d14f` dans Docker
Linux ARM64 hors réseau, Rust 1.94.1. Utiliser le banc
du projet avec `cargo +1.94.1 test --locked --offline
--config /cargo-home/unleash-f002-mysql-locked/source-config.toml`.
Les sélections exécutées sont `-p unleash-store --test
t_f002_005_migrations`, `-p unleash-daemon --test
t_f009_discovery_receipt_ipc`, le test de fraîcheur
`discovery::decision::tests::project_registry_policy_limits_observation_and_intent`
au Store, `-p unleash-store --test t_f009_009_decision_preparation`,
`-p unleash-agent-worker`, les quatre cas daemon `worker_launch::tests::t_f005_001`
et `-p unleash-daemon --test t_f010_list_worktrees_ipc`.
Elles rendent respectivement 7, 7, 1, 1, 11, 4 et 2 cas
réussis, soit 33, zéro échec et zéro ignoré. Clippy strict
sur les quatre crates avec les trois suites F009/Store et
rustdoc Store/protocole passent. Rustfmt rend un écart sur
une ligne de la fixture, seul motif du terminal 1.

`2bd709e` applique exactement cette présentation, sans
autre changement. Le test de refus en lecture seule,
Rustfmt sur Store, daemon, protocole et worker et Clippy
strict sur `t_f009_009_decision_preparation` rendent 0.
Les empreintes de la campagne de composition et du rejeu
final sont `d6a7731624337d7d10dbdd5f5ec6bea625ad2196c5b56dc96f51a3971f78336e`
et `78c64dc87fce4da4c8c571203518a481fed9dec6d025a9766b1810fe5cad3d89`.

Le prochain témoin F009/F016 doit lire le reçu retenu
par blocs sur le socket, vérifier taille et digest, puis
observer l’effet d’une révocation pendant la lecture.
Les autres variantes de décision et la sortie M4 gardent
leurs preuves propres.

La branche du lot `task/g0005-m4/f009-access-observation`
est supprimée et sa ref absente. ROOT a rendu le checkout
emprunté à `task/g0003-m2/npm-advisories@c49f1a4`, propre.
Les 12 relevés bruts et deux patches appliqués de ce pack
ont été examinés puis retirés après mise à jour du suivi
(126 976 octets alloués). Les noms relevés ci-dessus désignent
les essais historiques résumés dans ce journal. Le banc a
retiré 11 snapshots du lot (203 416 Kio alloués). La source
du renderer et le cache de compilation sont partagés.

#### Lecture du reçu par blocs

ROOT réemprunte `.claude/worktrees/g0003-m2-npm-advisories`,
depuis sa branche d’origine propre `c49f1a4`. Le lot
`task/g0005-m4/f009-receipt-blocks` part de `2bd709e`.
Sol `/root/m3_recovery_entry_spec`,
`01a221f9-9100-7123-b82c-b15f1ee82c7d`, parent ROOT,
Codex2, écrit exclusivement le témoin IPC. La fixture doit
présenter un reçu conservé trop volumineux pour une trame,
retrouver la référence exacte et reconstruire les octets
par `GetDiscoveryReceipt` puis `ReadArtifact`. ROOT vérifiera
les blocs, la fin, la taille et le digest dans Docker sous
`.claude/evidence/g0005-m4/f009-receipt-blocks-20261128/`.
La révocation après un premier bloc vient après ce nominal.

Le témoin seul `c54d7b02aa095165cb3938d0cd4955f8148beef0`
crée le reçu par les commandes usuelles du daemon de
fixture. Après réouverture, ses 8 389 063 octets conservés
dépassent la trame de 8 388 608 octets. Docker exécute
`t_f009_005_reads_retained_discovery_receipt_in_blocks`
et atteint `GetDiscoveryReceipt`, qui renvoie
`InvalidArgument` et une requête non prise en charge.
Un échec, zéro ignoré, terminal 101. Relevé
`docker-f009-receipt-blocks-red.log`.
Sol reprend le raccord des deux lectures et la
projection bornée par blocs sur cette base. Les
preuves de taille, digest et réassemblage sont encore
à produire sur le port. Historique et révocation gardent
leur qualification propre.

Sol remet le candidat `908370f51dd11ff602ee8f9e520fd8951a5db928`,
fils du témoin rouge. Le checkout est rendu propre à ROOT et
`git diff --check HEAD^ HEAD` passe selon la remise. Le candidat
sert le reçu en ligne si la réponse entière tient dans la trame,
ou rend la référence exacte et permet la lecture par blocs d’au
plus 1 048 576 octets. Le Store relit la portée et le contenu à
chaque bloc. Le témoin nominal est inchangé. ROOT prend en charge
sa validation Docker, les contre-revues et l’intégration. Les
sources externes, les trajectoires historiques, la révocation en
cours de lecture et le coût de relecture complète restent ouverts.

Docker Linux ARM64, Rust 1.94.1, s’arrête avant l’essai nominal
sur `908370f` (code 101). `rusqlite` ne dispose pas de `FromSql`
pour les cinq lectures directement en `u64` dans `receipt_read.rs`.
Relevé `docker-f009-receipt-blocks-candidate.log`. ROOT rend le seul
fichier au même agent. Le correctif doit lire le type `i64` de la
colonne, puis contrôler la conversion. Le témoin IPC reste inchangé.

Sol rend le correctif `6066ee98c0174e24802ead7cfe1399121a2a403d`
avec les cinq conversions contrôlées dans le seul fichier attribué.
`git diff --check HEAD^ HEAD` est vert et le checkout est libéré.
ROOT reprend la compilation et le même essai nominal au prochain
créneau Docker.

ROOT lance l’essai socket sur `6066ee9` dans Docker Linux ARM64.
Relevé en cours `docker-f009-receipt-blocks-fixed.log`.

Le cas nominal passe sur `6066ee9` (un réussi, zéro ignoré,
code 0). Les huit cas de la suite socket passent ensuite sur
le même SHA, zéro ignoré. Rustfmt demande onze ajustements
dans trois fichiers. Clippy ciblé reste à relever dans
`docker-f009-receipt-blocks-suite.log`. ROOT confie les lectures
indépendantes du même candidat à `/root/m3_recovery_entry_standards`
et `/root/m2_standards_c2`. Le lot reste sur sa branche.

Clippy strict ciblé termine sans diagnostic. Le code 1 de la
campagne vient du contrôle Rustfmt. Les deux revues rendent GO
pour le nominal local. Elles confirment la reconstruction à
l’octet et la vérification de la trame entière. La relecture du
fichier entier pour chaque bloc et les variantes non testées sont
documentées. ROOT doit appliquer le formatage et rejouer la suite
avant de faire avancer le jalon.

#### Lecture par blocs intégrée à M4

ROOT applique le diff de Rustfmt produit dans Docker et vérifie
les trois empreintes avant le commit `ab75b27`. Huit tests
socket, un Store et neuf protocole passent. Le lint du témoin
échoue après formatage sur 101 lignes pour 100 autorisées. Sol
déplace les assertions RFC 8785 et d’identité dans un helper
sur `699965ea3538543f3cc4d74f02fcdcd5d5fd93e0`. Standards relit
le delta et confirme le même parcours, les mêmes octets et
toutes les assertions. Les deux revues métier restent valides.

Le banc Linux ARM64, Rust 1.94.1, vérifie cet arbre exact.
`cargo fmt -p unleash-daemon -p unleash-protocol -p unleash-store -- --check`,
`cargo test --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc -- --test-threads=1`,
`cargo test --locked --offline -p unleash-store --test t_f009_009_decision_preparation -- --test-threads=1`,
`cargo test --locked --offline -p unleash-protocol --lib` et
`cargo clippy --locked --offline -p unleash-daemon --test t_f009_discovery_receipt_ipc -- -D warnings`.
Les commandes avec dépendances utilisent la configuration de
source hors ligne du banc. Huit cas socket, un cas Store et neuf
cas protocole passent, zéro ignoré. Rustfmt et Clippy strict
terminent à zéro. Empreinte du relevé examiné
`4a0d8897feafe60c8a4a5adbe9700aae141081bd3314aa8c4f9e9aec35cc897a`.

ROOT fusionne le lot dans `goal/g0005-m4` avec
`979c7c00beb90a30a0c0a7ca8351f95785e27753`. L’arbre
`66047b59ba19f845a81f8496f378e46892ba3dc6` est identique à
celui du candidat qualifié. Sur socket après redémarrage, le
client assemble les 8 389 063 octets au-delà de la trame de
8 388 608 octets, contrôle le digest et observe la fin exacte.
La qualification couvre le registre de projet vide. Chaque
bloc relit le fichier conservé en entier. Révocation en cours
de lecture, pagination historique, sources externes et clôture
de M4 gardent leurs contrôles propres.

Le retour de fusion et la ref ont confirmé `979c7c0` après
une attente d’E/S. `task/g0005-m4/f009-receipt-blocks` a été
supprimée et sa ref est absente. Le checkout emprunté est
rendu propre à `task/g0003-m2/npm-advisories@c49f1a4`, dont
le travail reste disponible pour la composition M2. Après
reprise des résultats et des limites dans le journal, ROOT
a retiré les sept fichiers jetables du lot (53 248 octets
alloués) et les quatre copies Docker exactes (77 400 Kio
alloués). Le cache partagé reste en service. Les noms de
relevés ci-dessus décrivent les contrôles historiques.

#### Lecture d’un reçu après restriction de projet

`/root/m3_recovery_entry_spec` confirme sur `979c7c0` le
port `UnleashStore::commit_command` utilisé dans le témoin
`SuspendSubject`. Pour la prochaine preuve, la fixture crée
le reçu sur socket puis ferme le daemon. Un seul Store lit
le premier octet sous l’identité auteur, engage la suspension
de cet auteur par un opérateur distinct, puis relit son statut.
La même référence à l’offset 1 doit rendre `NotFound`.

ROOT emprunte `g0003-m2-npm-advisories`, propre, depuis
`c49f1a45677aae306b41b3a3e86a6957f9220b5f`, et ouvre la branche
`task/g0005-m4/f009-receipt-scope` depuis le SHA M4 exact.
Le même agent (Sol, Codex2, parent ROOT, conversation existante)
écrit uniquement le témoin `t_f009_discovery_receipt_ipc.rs`.
ROOT exécute dans Docker et remet le checkout après qualification.
Cette preuve porte sur le Store. La transition au cours d’une
connexion active reste à établir.

Le témoin `96a7d221641d41cb19488a467c21cfcb06474e96` obtient deux
GO statiques et passe les neuf tests du fichier. ROOT applique
les deux hunks exacts de Rustfmt, en `9a7e5693967db45e401de1550fe5b38a11a5af78`.
Dans le banc Linux ARM64 Rust 1.94.1, le candidat final passe
le même fichier de tests, Rustfmt et Clippy strict. Le relevé
examiné porte l’empreinte
`146b957bb16325e727085f80bc269ab1936d8c7e95b781e51a8763d4ff3cac5a`.

```sh
cargo +1.94.1 test --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --test t_f009_discovery_receipt_ipc -- --test-threads=1
cargo +1.94.1 fmt -p unleash-daemon -- --check
cargo +1.94.1 clippy --locked --offline --config /cargo-home/unleash-f002-mysql-locked/source-config.toml -p unleash-daemon --test t_f009_discovery_receipt_ipc -- -D warnings
```

Neuf réussis, zéro échoué ou ignoré, terminal 0. ROOT fusionne
en `c6ff4f455c05b169b0fab4f94c6aedbd7f899bb4`, avec l’arbre exact
`a786ba0b8c32ee9040cd44304858805689fdd3f3`. Le premier octet est
lisible. Une suspension de projet engagée par l’opérateur de
fixture distinct se relit à sa révision durable. Le bloc suivant
du même reçu est masqué. La vérification de restriction active
sur IPC reste à exécuter.

ROOT vérifie le retrait de `task/g0005-m4/f009-receipt-scope`
et rend le checkout propre à `task/g0003-m2/npm-advisories@c49f1a4`.
Les deux relevés bruts (11 264 octets alloués) et les deux
copies Docker (38 720 Kio alloués) sont retirés après acceptation.
Les chemins sont vérifiés absents. Le cache et le donneur renderer
partagés restent en service.

### 28 novembre — Schéma SQLite courant intégré

ROOT reprend le candidat `3f551dc0f5b57d1f03ea8cf136101254945bb23a`.
Docker Linux ARM64, Rust 1.94.1. Le test `cargo test --locked --offline
-p unleash-store --all-features --test t_f002_010_backup_restore` avec
le registre hors réseau du banc termine à 5/0/0. `cargo fmt -p unleash-store
-- --check` et `cargo clippy --locked --offline -p unleash-store --lib
--tests --all-features -- -D warnings` passent, terminal 0. Le témoin
compare les fichiers principal et WAL après le refus du catalogue source.
La panne directe au commit de suivi reste couverte par la revue statique,
sans témoin Docker dédié. [Qualification et revue](../g0004-m3/journal.md#préservation-des-fichiers-de-la-source-de-restauration)

ROOT fusionne sur `goal/g0005-m4@d3b14e4756b805165b2ca734bc39c13ceb3f7332`.
L’arbre `e7b360f7ec2dad7b2926fb1a2abf7c4463915cd7` est identique au candidat
testé. La branche `task/g0004-m3/sqlite-current-schema` est retirée sans
force. Le checkout propre `g0003-m2-backup-terminal` est rendu à
`task/g0003-m2/backup-terminal@62b599e`. M4 garde ses critères de sortie.


### Préparation du raccord F010 au bail durable

ROOT réutilise l’appui en lecture seule `/root/m3_mysql_principals_spec`,
Astra 6.2 Max, UUID `01a221ac-81e7-7560-a1bc-efca3c32883e`, parent ROOT et
compte de la session. Comparer `b332ae3` et `8034909` au jalon
`d3b14e4`, puis nommer le témoin de fixture minimale, ses assertions et
le premier port manquant entre plan, bail et observation. Aucun changement
de schéma ni lancement de test par l’appui. Le banc M4 historique est retiré.
Les qualifications restantes utilisent `tools/bench/bench.sh … shared`
et l’image `unleash-bench:1.94.1-bookworm-20261124`.
[Retrait](../g0003-m2/journal.md#retrait-de-lancien-banc-m4)


L’appui confirme que `d3b14e4` contient les deux deltas. L’adaptateur
Git produit déjà le CAS sur ref non checkout et vérifie l’OID après
mutation. Le témoin de réouverture du journal utilise un exécuteur
simulé, sans dépôt et avec `Fence::ZERO`. Le writer applique ce
fence aux actions et laisse `resource_lease_id` vide.

La première tranche indépendante de F005 associe la cible temporaire
et le bail courant à la décision de publication. Le témoin acquiert A,
libère A et acquiert B pour la même cible. A doit rendre `StaleFence`,
zéro dispatch et la même ref. B garde son identité et son fence dans
l’action durable, puis le CAS et l’observation sont corrélés et relus
après redémarrage. Les tables `actions`, `resource_leases` et
`resource_fences` existent déjà. Le stockage du candidat immuable et
des OID observés reste à fixer selon le contrat F010. Aucun test exécuté
pour ce raccord à ce stade.


ROOT réutilise le checkout libéré `g0003-m2-backup-terminal` pour
`task/g0005-m4/f010-dispatch-lease@d3b14e4`, avec retour prévu à
`task/g0003-m2/backup-terminal@62b599e`. L’appui Astra ci-dessus reprend
en écriture exclusive le témoin `t_f010_006_dispatch_requires_current_ref_lease`
dans `broker_journal_sqlite_tests.rs`. La fixture compare l’ancien bail
et le bail courant sans effet Git réel. ROOT qualifie le rouge avec le
banc partagé, image `unleash-bench:1.94.1-bookworm-20261124`, label
`m4-f010-dispatch-lease`. Le raccord produit vient après cette preuve.


Le témoin `1025f25` atteint le refus attendu du writer à l’intention A,
puis rencontre une seconde panique au nettoyage du Store dans Tokio.
ROOT en conserve l’échec et demande un correctif de fixture séparé.
`ebd105eb04ec0f1715da8858c3e509f5ffc0f4cf` garde le Store hors runtime
et tous les oracles. Le contrôle partagé exécute
`cargo +1.94.1 test --locked --offline -p unleash-daemon --lib broker_journal::sqlite_tests::t_f010_006_dispatch_requires_current_ref_lease -- --exact`
avec la configuration locale du registre MySQL. Le renderer construit
pour le premier témoin est réutilisé après vérification qu’il est
inchangé. Le test compile en 13,54 s. Il donne 0/1/0, 75 filtrés et
terminal 101, sur « le writer doit accepter le fence du bail courant
avant sa libération ». Le harnais termine normalement.
Contrôle exact (`../../../evidence/g0005-m4/f010-dispatch-lease/docker-red-ebd105e.log`)

Le même agent reprend en écriture sur le journal SQLite du daemon et
les opérations d’action du writer Store. L’identité du bail, son fence
et l’enregistrement de dispatch doivent être contrôlés dans la décision
du writer. Le témoin emploie seulement l’exécuteur de fixture et garde
les preuves A refusé, B accepté et observation relue. Le schéma courant
et les autres lots restent hors du mandat. ROOT garde le banc et
intégrera après la suite et les lints pertinents.


`721ad11d6be4dafed00f009c9b9411d02f66e422` lie la ref au bail exact
dans `broker_writer.rs` et le revérifie dans la transaction d’engagement.
Dans le même banc, la suite `broker_journal::sqlite_tests::` passe ses
quatre cas, la suite `t_f002_009_leases_fences` son cas et la suite
`t_f018_012_broker_phases` ses 14 cas, soit 19/0/0.
Rustfmt signale le fichier de fixture, terminal 1. Clippy n’a pas
été exécuté sur ce SHA. La revue indépendante `/root/m3_recovery_entry_spec`
(UUID `01a221f9-9100-7123-b82c-b15f1ee82c7d`) donne GO sur le contrôle
transactionnel et l’oracle de réattribution. L’expiration isolée
et le parcours avec exécuteur Git restent des vérifications propres.
Résultats intermédiaires (`../../../evidence/g0005-m4/f010-dispatch-lease/docker-writer-721ad11.log`)


#### Intégration du contrôle du bail F010

`da0a752fdb723893536b2f65d69c915bb99a588a` formate les deux groupes
d’imports du témoin. ROOT rejoue les trois suites du candidat dans
`unleash-bench:1.94.1-bookworm-20261124`, sur le registre commun
en mode hors ligne avec `--locked --offline`.
Quatre tests daemon et quinze Store passent, 0 échec et 0 ignoré.
`cargo +1.94.1 fmt -p unleash-store -p unleash-daemon -- --check`
passe. Clippy strict `-p unleash-store --lib --test t_f018_012_broker_phases
--test t_f002_009_leases_fences` puis `-p unleash-daemon --lib` réussissent
avec `--locked --offline` et la même configuration. Terminal 0.
Le journal a pour SHA-256
`2c31bdd73113ed386794a1b52df06efa57dfbe0c790fd2b227da1f14c90f80bc`.
Qualification au SHA exact (`../../../evidence/g0005-m4/f010-dispatch-lease/docker-writer-da0a752.log`)

ROOT compose `goal/g0005-m4@acd4e1bfa332d44e530dbfaf63ce92be02cf2b31`,
arbre `5e6a15ee5147d126bfe0d20c9da53925a1e5efdb` identique au candidat.
Le témoin prouve le refus du premier propriétaire avant appel et la
lecture de l’observation du second après réouverture. L’échéance seule,
le raccord à l’exécuteur et la preuve de sortie M4 restent ouverts.
La copie Docker `m4-f010-dispatch-lease` est retirée sous le verrou du banc,
250 540 Kio alloués. Son absence est vérifiée.


Le checkout emprunté est rendu propre à
`task/g0003-m2/backup-terminal@62b599e`. La branche de tâche
`task/g0005-m4/f010-dispatch-lease` est retirée sans force et
son absence est vérifiée. Le prévol partagé passe après retrait.


### Oracle isolé de l’échéance F010

L’appui `/root/m3_recovery_entry_spec` (`01a221f9-9100-7123-b82c-b15f1ee82c7d`,
parent ROOT, compte actif) relit `acd4e1b`. La fixture `open_git_journal_fixture`
permet de faire expirer uniquement le bail de la ref. La décision, l’action
et le fence restent valides. À l’égalité avec l’échéance du bail, attendre
`StaleFence`, l’action toujours autorisée, zéro marqueur et événement de
dispatch, et zéro appel à `BrokerExecutionSpy`. Le prédicat actuel donne
cette prévision statique. Aucun essai. Le checkout `g0005-m4-ipc-raccords`
contient des modifications de discovery et reste réservé. ROOT affectera le
témoin à la première capacité réutilisable sur une base M4 propre.

ROOT réserve le checkout propre `g0003-m2-npm-advisories` depuis
`acd4e1b` pour le seul témoin. La branche précédente
`task/g0004-m3/native-worker-wire@43b2d85` est préservée. Le témoin
`44fb8cec5bd26e327204bab93bbd574cc4287279`, livré par le même agent,
passe le filtre `broker_journal::sqlite_tests::t_f010_006_expired_ref_lease_blocks_dispatch`
dans `shared`. Un réussi, zéro échec, 76 filtrés. Le banc s’arrête à
Rustfmt. ROOT applique ses deux mises en forme et relaie la revue
indépendante. `/root/m3_recovery_entry_standards` donne GO sur
`a2730edabcdfff4708db310680dc986227b16725`. Le dernier rejeu est en
cours sur le banc, label `m4-f010-lease-expiry`, preuves
`g0005-m4/f010-lease-expiry`. Aucune écriture Git par le produit
ni autre effet dans le test. Le checkout revient à `43b2d85` après acceptation.

Après mise en forme, `a2730edabcdfff4708db310680dc986227b16725`
repasse le test exact (1/0/0, 76 filtrés) et Rustfmt `-p unleash-daemon
-- --check` dans Docker. Clippy `-p unleash-daemon --lib --tests --
-D warnings` termine 101 avec 28 diagnostics de modules doubles,
indexations et attentes dans `worker_launch/tests.rs` et
`daemon/startup_ownership_tests.rs`. Le delta F010 ne touche aucun
de ces fichiers. Le test exact, le formatage et la revue indépendante
qualifient le témoin. La gate Clippy d’ensemble reste ouverte.
ROOT intègre en `4dbd6822365227f63100d7aecd175ec54f18aa7b`, arbre
`a27ea2c0d5c3bc6a079294cac1253ae2ff6002ce` identique au candidat.
L’essai avec l’exécuteur Git reste à réaliser.

ROOT retire la copie `m4-f010-lease-expiry` sur le banc et vérifie
son absence. Elle représentait 250 540 Kio alloués. L’image et les
volumes communs restent en service.

`g0003-m2-npm-advisories` revient propre à
`task/g0004-m3/native-worker-wire@43b2d85`. La branche
`task/g0005-m4/f010-lease-expiry` est supprimée par `git branch -d`
et sa ref est absente. Le journal complet `a2730ed` reste utile
pour les diagnostics Clippy hors du témoin F010.

## 29 novembre — Observation du refus d’adoption Git

`/root/m3_recovery_entry_spec` (`01a221f9-9100-7123-b82c-b15f1ee82c7d`, Sol, compte actif, parent ROOT) a identifié sur `4dbd682` le CAS de fixture et la projection qui ne conserve pas encore `TARGET_MOVED`. Le registre actuel expose projets et worktrees. La lecture d’un candidat Git durable et la commande `PublishIntegration` restent ouvertes.

ROOT lui prête `g0003-m2-npm-advisories` depuis `task/g0004-m3/native-worker-wire@43b2d85`, branche `task/g0005-m4/ref-adoption-git@4dbd682`. Le témoin exact `t_f010_006_records_git_target_moved_without_overwriting_it` utilise un dépôt temporaire du test, le CAS Git, le broker et le writer SQLite. Il vérifie la ref, les octets du checkout de fixture, puis l’observation corrélée après réouverture. ROOT exécute rouge puis vert dans `shared` sur l’image commune, label `m4-f010-ref-observation`, pack `.claude/evidence/g0005-m4/ref-adoption-git/`. Le dernier consommateur libéré, ROOT rend le checkout et retire la branche et la source intégrées.

### Rouge du motif TARGET_MOVED après le CAS

Deux tentatives s’arrêtent avant compilation. L’index par défaut n’a pas SQLx. La configuration du registre SQLx sans le `CARGO_HOME` inscriptible échoue à l’extraction d’`adler2`. ROOT associe les deux paramètres déjà disponibles dans le volume commun. Le contrôle démarre sur `1e957a3c66ff1cf56e913276141a1b2fea7d9726`, avec le renderer M3 réutilisé après égalité vérifiée de ses entrées. Le filtre exact F010 contrôle la préservation de la ref, puis reçoit `OutcomeUnknown` au commit de l’observation attendue. Un échec métier, 77 filtrés et terminal 101. Le registre réutilisable est documenté dans la [recette du banc](../../../../tools/bench/README.md#registre-hors-ligne-pour-les-arbres-avec-sqlx).

L’écrivain remet `fb0e43f121026465722e39731e16124de75c674c`. Le correctif borne `TARGET_MOVED` à l’observation de l’échec d’un CAS de référence locale, liée au dispatch. ROOT lance les filtres F010, Rustfmt et Clippy ciblé sur ce candidat et les deux revues indépendantes. Le raccord avec un candidat durable et la commande publique gardent leurs critères.

### Qualification et intégration du refus TARGET_MOVED

Les revues `/root/m4_git_ref_spec` et `/root/m4_git_ref_standards`
acceptent l’oracle de `00185b6`. Il exige le motif exact, un seul reçu
et un seul dispatch corrélé au bail après réouverture. Il vérifie aussi
la ref et le checkout de fixture. ROOT relit le delta de compilation
de `3555abd` puis les seuls changements de formatage de `9c3ab71`.

Sur `9c3ab713017abdb444d73a725209cf8a725055bd`, le banc `shared`,
image `unleash-bench:1.94.1-bookworm-20261124`, exécute
`cargo +1.94.1 fmt -p unleash-daemon -- --check`. Trois lancements
`cargo +1.94.1 test --locked --offline -p unleash-daemon --lib`
filtrent `broker_journal::sqlite_tests::t_f010_006`,
`git_ref_adoption::tests::t_f010_006` et
`broker_journal::tests::git_target_moved_requires_the_exact_git_ref_observation`.
Ils rendent 3, 2 et 1 essais réussis, 76, 77 et 78 filtrés, aucun échec
ni ignoré. `cargo +1.94.1 clippy --locked --offline -p unleash-daemon
--lib -- -D warnings` réussit. Les commandes de test et Clippy utilisent
le [registre SQLx du banc](../../../../tools/bench/README.md#registre-hors-ligne-pour-les-arbres-avec-sqlx).
Terminal 0. ROOT intègre sur `85bc8056b514bcc921db14885b3a863f4fb362b1`,
arbre identique `6d88c4f71267bebe0b45e8cc7194a49b518bb1f8`.

La preuve couvre le CAS Git de fixture et l’observation durable de son
refus. Le lecteur du candidat durable, la commande `PublishIntegration`,
les gates de sortie M4 et Clippy sur tous les tests restent ouverts.
La branche `task/g0005-m4/ref-adoption-git` est retirée sans force.
La copie Docker reste affectée à M3, qui la réutilise au SHA de son candidat.
Le checkout `g0003-m2-npm-advisories` revient propre à
`task/g0004-m3/native-worker-wire@43b2d85`. ROOT retire huit journaux du
pack accepté après transcription, 53 394 octets logiques. Le pack et
la ref temporaire sont absents. Le journal d’ensemble Clippy reste
utile au diagnostic des autres tests du daemon.

`/root/m4_git_ref_spec` reprend en lecture seule la recherche du port
existant qui charge le candidat d’intégration depuis SQLite sur
`85bc805`. Résultat attendu sous ROOT, le contrat et le témoin local
qui précèdent le raccord public. Aucun checkout supplémentaire.

La revue confirme l’absence du lecteur de candidat Git. Le point
d’appui Store est le snapshot du projet et la lecture par projet et ID.
Le port doit restituer, depuis la même lecture, l’état et la révision de
préparation, le dépôt rattaché, la ref directe et les deux bornes du CAS
dont l’ancienne peut être `ref_absent`. Prochain témoin : créer un
candidat de fixture sur le schéma courant, rouvrir et relire sa ref et
sa précondition. La règle pré-V1 impose la création directe du nouveau
schéma et une base de développement recréée après évolution.

### Témoin du candidat durable F010

ROOT réutilise `g0003-m2-npm-advisories` propre sur
`task/g0004-m3/native-worker-wire@43b2d85`. La branche
`task/g0005-m4/durable-integration-candidate` commence à
`85bc8056b514bcc921db14885b3a863f4fb362b1`.
`/root/m3_recovery_entry_spec` (`01a221f9-9100-7123-b82c-b15f1ee82c7d`,
Sol, compte actif, parent ROOT) prépare le seul témoin Store du port
interne derrière `PrepareIntegration` et `PublishIntegration`.
Il doit engager un candidat, rouvrir le Store et relire depuis son
projet les OID, le profil Git et la révision d’origine, puis vérifier
la réponse masquée hors projet. Le contrat d’OID réutilise
`unleash_protocol::GitObjectId`. La préparation qualifiée et l’admission
du broker gardent leurs preuves respectives. ROOT exécute le filtre
et les gates du SHA dans le banc commun. Après intégration, ROOT
rend le checkout et clôture la branche et la copie de source affectée.

Sur `354dc4fc0adeb3090ffe12a626f369e1fd0503a3`, le témoin
`t_f010_004_reopens_the_project_integration_candidate` associe
deux projets à un `repo_id` homonyme. Il engage un candidat avec
OID cible observé en SHA-256 et un autre avec `ref_absent`. Après
réouverture, il compare les préconditions, révisions et identités
et demande les deux candidats depuis l’autre projet.

Dans `shared`, le filtre `cargo +1.94.1 test --locked --offline
-p unleash-store --test t_f010_integration_candidate_store
t_f010_004_reopens_the_project_integration_candidate -- --exact`,
avec le registre SQLx, confirme le rouge de compilation. E0432 pour
les types, E0599 pour les méthodes de lecture et d’écriture. Terminal
101 avant assertions.

Le même writer reprend le port et le DDL de création. Il vérifie le
rattachement et la révision à l’engagement et relit la ligne immuable
scopée au projet dans un snapshot. La commande publique devra vérifier
la préparation et confronter l’identité du dépôt conservée à celle en
vigueur. La vérification du schéma courant rejoint les tests à la remise.

Le writer remet `1e015be78e809bd83ada10ce3f82df48d20a71f0`, schéma SQLite
v31 créé à vide. L’insertion vérifie la révision du projet et l’unicité
du dépôt rattaché dans sa transaction. La lecture cible projet et
candidat, conserve le chemin enregistré et restitue `ref_absent`
pour l’ancienne valeur absente.

ROOT contrôle ce SHA dans `shared` avec la copie Docker M3, le
renderer à entrées identiques et le registre SQLx verrouillé. Le
filtre exact de réouverture réussit, tout comme les six essais de
`t_f002_005_schema_open`. Aucun échec ou ignoré sur ces sept tests.
Rustfmt signale deux écarts, terminal 1. Clippy n’est pas atteint.

Les revues `/root/m4_git_ref_spec` et `/root/m4_git_ref_standards`
confirment les frontières de lecture et d’insertion et demandent
d’observer le chemin relu et les refus sans insertion sur révision
périmée ou rattachement ambigu. Le writer reprend ces témoins et le
formatage sur le même checkout. ROOT qualifiera le SHA résultant.

Sur `bf7dfae` puis `0052613`, les trois témoins candidats et les six
essais de schéma réussissent. ROOT applique le diff de Rustfmt au
test. Sur `0052613`, Rustfmt passe et Clippy signale huit `unwrap` dans
les helpers de fixture. Le writer propage leurs erreurs via
`TestResult` dans `f99d099`, sans changer les oracles. ROOT porte le
dernier hunk Rustfmt sur `e77da71`.

La lecture indépendante identifie le prochain raccord
`PrepareIntegration` dans `handle_command_frame`. Réserver l’essai
sur un dépôt de fixture avant Git, puis lier le candidat, son
`IntegrationPrepared` et le reçu dans la même finalisation. Le premier
témoin attend un fast-forward préparé dont la cible reste immobile,
le même candidat et reçu après réouverture, puis le refus d’une
nouvelle préparation lorsque la cible a bougé. Cette étape garde
ses preuves séparées de celles du Store et du CAS de publication.

### Intégration du candidat durable F010

Le 29 novembre, ROOT qualifie `e77da7136f13c08c3064cf449542f443f9f2118c`
avec Rust 1.94.1, Linux ARM64, `shared`, le registre SQLx et le même
renderer. `cargo +1.94.1 fmt -p unleash-store -- --check` passe.
`cargo +1.94.1 test --locked --offline -p unleash-store
--test t_f010_integration_candidate_store --test t_f002_005_schema_open`,
avec le `--config` du registre du banc, réussit neuf tests. Les trois
témoins F010 prouvent la relecture exacte sur deux projets, le refus
de révision périmée et le refus de rattachement ambigu sans insertion.
Les six essais F002 vérifient l’ouverture du schéma courant. Aucun
échec ni ignoré. `cargo +1.94.1 clippy --locked --offline -p unleash-store
--lib --test t_f010_integration_candidate_store -- -D warnings` passe
avec le même registre. Terminal 0.

`/root/m4_git_ref_standards` vérifie le SHA, les oracles inchangés
et la sortie réelle et donne son GO. ROOT intègre sur
`goal/g0005-m4@e57b7486cb236011263a1e0ba302e537b4e508ea`,
arbre identique au candidat `466186ecb49c2fd391dae4bc234d3907cc20fed3`.
L’intégration couvre le port de stockage SQLite v31. Les commandes IPC
et la qualification complète du jalon restent à mener. Le journal
final examiné portait l’empreinte
`f460c6d16e1cce4cff43580f3cde38351be7393cf7644eda97c49c83ce676de4`.

La branche intégrée est retirée sans force. Le checkout prêté
revient propre sur `task/g0004-m3/native-worker-wire@43b2d85`.
La copie Docker commune est rendue à M3 avec le renderer compatible.
Les six journaux bruts de ce lot sont retirés après examen et report
des résultats (25 490 octets logiques). Leur pack est absent.

### Raccord de préparation F010 sur IPC

ROOT réutilise le checkout `g0003-m2-npm-advisories` revenu propre
sur `task/g0004-m3/native-worker-wire@43b2d85`. La branche
`task/g0005-m4/prepare-integration-ipc` part de `e57b748`.
`/root/m3_recovery_entry_spec` (`01a221f9-9100-7123-b82c-b15f1ee82c7d`,
Sol, `strong`, parent ROOT) écrit le premier témoin T-F010-004.
Le vrai socket reçoit `PrepareIntegration` sur un dépôt Git de
fixture, avec un mandat et une stratégie épinglés. Le reçu doit
désigner le candidat préparé. La ref cible reste stable. Après
réouverture, le même reçu et le même candidat sont relus.

ROOT exécute `cargo +1.94.1 test --locked --offline -p unleash-daemon
--test t_f010_prepare_integration_ipc
t_f010_004_prepares_and_reopens_a_fast_forward_candidate -- --exact`
avec le registre SQLx verrouillé, sur
`9dbd4c07d1b55b3efd7f44ac10f3b3a130f6bebb`. Le banc `shared`
réutilise le label physique `m3-native-output-completion` et son
renderer dont les entrées sont identiques. Compilation réussie.
Le témoin échoue sur `InvalidArgument` à la commande inconnue
`PrepareIntegration`. Un test exécuté, un échec, terminal 101.
Sortie (`../../../evidence/g0005-m4/prepare-integration-ipc/red-9dbd4c0.log#L294`)

Le même writer reprend la préparation fast-forward. Il vérifie le
mandat et la stratégie épinglés, réserve l’essai et son worktree
avant Git, puis engage le candidat, l’événement et le reçu ensemble.
Le rejet si la cible a bougé, les autres stratégies, la lecture
`GetIntegration` et la publication conservent leurs preuves propres.
ROOT rend le checkout et retire la branche après intégration.

Le candidat `0887918f4c04f62dc623087af381c977d7c4c4b7` ajoute
la réservation SQLite dans le schéma courant v32. La commande
vérifie le run, le mandat et une stratégie `ff_only` typée, puis
journalise la création du worktree avant Git. Le writer est
censé engager le candidat, l’événement et le reçu dans la même
transaction après observation. La tranche porte sur une cible
directe existante, le profil Standard/BrokerOnly et une fixture
sans validation de candidat déclarée. Le témoin relit aussi
l’allocation du worktree et l’événement causal. ROOT lance le
même filtre exact sous Docker. `/root/m4_git_ref_spec` et
`/root/m4_git_ref_standards` relisent chacun le SHA figé.

Sur `0887918`, le filtre de préparation sur socket réussit.
Un essai réussi, aucun échec ni ignoré, fin en 0,53 s après
compilation. Rustfmt demande encore une correction, terminal 1.
ROOT réutilise le même SHA dans le banc pour les contrôles
indépendants. `cargo +1.94.1 test --locked --offline -p unleash-store
--test t_f010_integration_candidate_store --test t_f002_005_schema_open`
réussit neuf cas, avec six cas de schéma neuf et trois cas
candidat. `cargo +1.94.1 clippy --locked --offline -p unleash-daemon
-p unleash-store -p unleash-protocol --lib --test
t_f010_prepare_integration_ipc -- -D warnings` passe. Les deux
commandes prennent le `--config` du registre SQLx verrouillé.
Terminal 0 pour ces contrôles indépendants.
Socket (`../../../evidence/g0005-m4/prepare-integration-ipc/candidate-0887918.log#L444`) ·
Store et Clippy (`../../../evidence/g0005-m4/prepare-integration-ipc/store-and-clippy-0887918.log#L83`)

La revue Standards distingue un refus certain déjà observé
et l’absence de résultat. `classify` rend encore
`GIT_OUTCOME_UNKNOWN` au rejeu d’un `ObservedFailure` certain.
Elle demande aussi un HEAD résolu distinct de l’OID source
et des modifications staged et non staged dans la fixture.
La revue Spec demande le témoin de reprise au
`C1BeforeCommandCommit`, après observation de l’effet Git.
Après réouverture, la même commande doit conserver l’issue
inconnue, un seul worktree et aucun nouveau résultat.
Le même writer reprend les témoins et le rejeu sur le checkout
réservé. Le candidat reste en qualification.

`25b7c2c7db776c00a2051dd57f1329dc43d59d3c` ne touche que le
témoin et sa fixture. HEAD, source et cible ont des OID distincts.
Le test compare HEAD résolu, index et octets modifiés. Les deux
cas ajoutés vérifient le rejeu du refus certain et celui d’une
finalisation interrompue après l’observation Git. ROOT lance
`cargo +1.94.1 test --locked --offline -p unleash-daemon --test
t_f010_prepare_integration_ipc t_f010_004 -- --test-threads=1`
avec le registre SQLx verrouillé sur le même banc.

Sur `25b7c2c`, les trois tests de fixture s’exécutent. Le nominal
avec HEAD distinct et la reprise après finalisation interrompue
réussissent. Le troisième échoue au rejeu du refus certain.
Le premier retour est `POLICY_REFUSED` et le rejeu rend
`GIT_OUTCOME_UNKNOWN`. Bilan 2 réussites, 1 échec, 0 ignoré,
terminal 101. Le writer reprend le classement à partir de
l’observation durable du dispatch corrélé.
Rouge métier (`../../../evidence/g0005-m4/prepare-integration-ipc/replay-fixtures-25b7c2c.log#L444`)

### Rejeu du refus certain de préparation F010

Le correctif `2affbccf3e7f6ca0fa81b312a606c001ac3f1e6b` restaure le
refus certain depuis l’observation du dispatch exact. La préparation
interrompue après observation et avant finalisation reste à réconcilier.
ROOT reprend le même filtre IPC en Docker `shared`, image
`unleash-bench:1.94.1-bookworm-20261124`, registre SQLx et label
`m3-native-output-completion`. Trois réussites, zéro échec, ignoré
ou filtré et terminal 0. Les revues Spec et Standards sont GO sur la
tranche `ff_only`. La publication, les autres stratégies et la résolution
des préparations interrompues restent ouvertes.
Trois essais IPC (`../../../evidence/g0005-m4/prepare-integration-ipc/prepare-replay-2affbcc.log`)

Rustfmt du daemon et du Store rend 1 avec un diff de présentation.
`/root/m3_recovery_entry_spec` applique les hunks sur le même checkout.
ROOT revalide le formatage, les trois cas IPC, les neuf cas SQLite et
Clippy strict sur le candidat figé avant intégration.
Diff Rustfmt (`../../../evidence/g0005-m4/prepare-integration-ipc/fmt-2affbcc.log`)

### Intégration de la préparation F010

Sol `/root/m3_recovery_entry_spec` applique les 49 hunks Rustfmt
dans sept fichiers sur `f300d1f840b3c4dcb43cc556a9ef6f24f8e1f265`.
Les deux revues du correctif de rejeu sont GO. ROOT qualifie l’arbre
`2fa822a4d38b84eded48ba5d9c4daf2a0db44dd8` dans le banc commun
Linux ARM64, image `unleash-bench:1.94.1-bookworm-20261124`.
Le label `m3-native-output-completion` réutilise le renderer dont
les entrées sont identiques. Cargo utilise le registre SQLx dans
le volume commun.

```sh
config=/cargo-home/unleash-f002-mysql-locked/source-config.toml
cargo +1.94.1 fmt -p unleash-daemon -p unleash-store -- --check
cargo +1.94.1 test --locked --offline --config "$config" -p unleash-daemon --test t_f010_prepare_integration_ipc t_f010_004 -- --test-threads=1
cargo +1.94.1 test --locked --offline --config "$config" -p unleash-store --test t_f010_integration_candidate_store --test t_f002_005_schema_open
cargo +1.94.1 clippy --locked --offline --config "$config" -p unleash-daemon -p unleash-store --lib --test t_f010_prepare_integration_ipc --test t_f010_integration_candidate_store --test t_f002_005_schema_open -- -D warnings
cargo +1.94.1 fmt -p unleash-protocol -- --check
cargo +1.94.1 test --locked --offline --config "$config" -p unleash-protocol --lib
cargo +1.94.1 clippy --locked --offline --config "$config" -p unleash-protocol --lib -- -D warnings
```

Trois essais IPC, neuf Store et neuf protocole réussissent.
Zéro échec ou ignoré, les deux campagnes ont le terminal 0. Le
témoin nominal compare le worktree source, l’index, les octets
modifiés et le reçu avant et après réouverture. Le refus certain
rend le même résultat après réouverture. Au C1 de finalisation,
le rejeu garde le dispatch et le worktree uniques, avec zéro
candidat ni reçu final. Les empreintes des journaux examinés sont
`75bc1f1682bd612070ea625bcc603c6f5e0b907982334c7bf068a08ba8213cf3`
et `5a3e9e7d0334bd867bbd5e87237beef0e66d2a2ac593202fa1c8444e7974530b`.

ROOT intègre sur `goal/g0005-m4@94f1eae28ee444da0474b8ff1ceda944c29aa4f3`.
Le merge a les parents `e57b748` et `f300d1f` et le même arbre
que le candidat testé. `git diff --check` passe. La qualification
porte sur `ff_only` en fixture locale et sur une base créée avec
le schéma courant. Publication, autres stratégies, réconciliation
des préparations interrompues et runner natif restent ouverts.

La branche `task/g0005-m4/prepare-integration-ipc` est supprimée
après vérification de son intégration. Le checkout prêté
`g0003-m2-npm-advisories` revient propre sur
`task/g0004-m3/native-worker-wire@43b2d85106f1c06fce9b7d4295b4fab6cb811661`.
Les deux journaux de qualification résumés ci-dessus sont
retirés, soit 20 384 octets logiques.

Le même Sol prépare en lecture seule le nominal
`PublishIntegration` sur `94f1eae`. Le prochain témoin doit
publier le candidat `ff_only` sur la ref directe d’un dépôt
de fixture et relire le résultat après réouverture. Avant
implémentation, établir les primitives disponibles pour la
lease de cible, le dispatch durable et la comparaison d’OID,
avec refus si la cible est checkout et conservation d’une
issue indéterminée. Le checkout revenu à M3 est disponible
pour son propriétaire.

## 1er décembre 2026 — Consolidation M4 sur `dev@f4122395` et passage `blocked` sur portes externes

- **Intégration et CI `5/5` (`46656756009`)** : le socle M4 (`F009`, `F010`) est intégré sur `dev@f4122395e4fc45180173c4296d53972e8767bb90` et passe en CI (`t_f009_discovery_receipt_ipc` `11`, `t_f010_list_worktrees_ipc` `2`, `t_f010_prepare_integration_ipc` `3`, `t_v1_store_2c` `8`, `t_v1_ipc_3b_d` `7`, `21` unitaires `unleash_daemon` (`13` `git_inspector::tests` + `8` `worktree_inventory::tests`) et `7` `unleash_protocol::worktrees::tests`).
- **Preuves `EV-*` et statut `blocked` (`INV-048`)** : [`qualification/m4/exit.md`](../../../../qualification/m4/exit.md) établi (`6 passed, 18 not_run, 0 failed` sur `24` lignes M4). Jalon passé de `in_progress` à `blocked` dans l'attente du raccordement nominatif éventuel des `18` lignes `not_run` et des portes externes `EXT-OS` (`ext4`, crash FS) et `EXT-MODEL` (scénarios polyglottes `A, C..G, L`).
