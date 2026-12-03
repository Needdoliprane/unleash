# g0000-v1 — Programme V1 complète d'OVPT Unleash

- Statut : in_progress
- Demandé : 2026-11-17T00:32:48+01:00 par l'utilisateur ; outil : Antigravity
- Branche : dev ; base : main@a8a4379a027b31aed4ff755b4d2175096bc8ede7
- Options : merge=oui, dry-run=non

## Objectif reformulé
Réaliser et qualifier la V1 complète distribuable et open source (Apache-2.0) d'OVPT Unleash sur la branche `dev` (poussée sur `origin` sans toucher `main`), en enchaînant les jalons M0 à M7 dans l'ordre du chemin critique : noyau durable Rust, 19 features (F001–F019), 240 exigences reliées à leurs tests `T-…` et preuves réelles `qualification/evidence/EV-….json`, parité GUI (Tauri 2 + React/TS) / TUI (Ratatui/Crossterm) / CLI sur les 58 groupes `PAR-…`, campagnes de pannes, sécurité et préparation de distribution/packaging.

## Rattachement
Jalons : M0 → M7 — Features : F001–F019 — Exigences : 240 REQ — Invariants : INV-001..INV-065 — Gates : GATE-ARCH, GATE-RUST, GATE-UI, GATE-AUTH, GATE-AUTOMATION, GATE-LOCAL, GATE-GUIDED, EXT-*

### Exécution Rust sur le poste

Exécuter Cargo, rustc, rustfmt, Clippy, rustdoc et les binaires Rust de test exclusivement dans Docker pour les travaux locaux du programme. Confier les validations natives Darwin à un runner macOS dédié. Chaque résultat indique la plateforme réellement utilisée.

### Session de réalisation

Le 28 novembre 2026, Louis demande de poursuivre Unleash avec le compte actif de la session. Le Goal natif `01a1eeb2-a996-7291-9f6d-1e99f6534683`, les branches et les preuves acquises sont conservés. ROOT organise les lots indépendants et intègre les résultats qualifiés. Dès qu’une opération dépend de Louis, ROOT applique l’[alerte d’intervention](../../../dev/goal-protocol.md#alerte-lorsquune-intervention-de-louis-est-nécessaire).

À chaque attente de banc, de revue ou d’intégration, ROOT affecte le prochain résultat vérifiable d’un lot indépendant à un agent disponible. Les [actions de clôture](../../current-state.md) indiquent les dépendances et les responsables. Les agents préparent les candidats en parallèle dans les checkouts disponibles. Les compilations qui utilisent le même cache Docker et les mutations d’une même branche restent sérialisées.

Préparer les transferts de sources et les revues dès qu’un candidat est figé. Donner le créneau de compilation suivant au contrôle court qui libère un écrivain ou permet une intégration. Pendant ce contrôle, continuer les lots dont le checkout et les entrées sont indépendants.

Le 28 novembre, Louis autorise ROOT à mobiliser un sous-agent Astra 6.2 Max pour diagnostiquer un blocage précis. ROOT borne le mandat aux opérations nécessaires et poursuit les lots indépendants. [Premier diagnostic M2](../g0003-m2/journal.md#28-novembre--montage-rétabli-et-versions-locales-m2-préservées).

### Schémas de développement avant la V1 publiable

Décision de Louis du 28 novembre 2026, applicable dès maintenant. Jusqu’à la V1 commercialisable et publiable, livrer la révision courante des schémas SQLite et MySQL sous forme de création complète sur une base vide. Pour essayer une évolution, recréer la base de développement désignée et repartir des fixtures de cette révision. Les données de développement sont jetables lors d’un changement de schéma. Une base non vide d’un autre schéma est refusée à l’ouverture et sa recréation est une action explicite.

Supprimer du plan pré-V1 les chaînes de migrations, backfills, conversions, downgrades et couches de rétrocompatibilité historique. Cette règle remplace les critères pré-V1 de migration du plan M2 et les obligations de mise à niveau du dossier F002. Requalifier les mêmes fonctions sur le schéma courant créé directement, y compris l’intégrité transactionnelle et la reprise du daemon sur cette révision. La V1 publiée fournit le premier schéma de référence. [Décision et suites](journal.md#schéma-courant-et-bases-jetables-avant-la-v1)

Le 29 novembre, Louis confirme que la règle s’applique aussi au code et
aux interfaces. Qualifier les composants de la même révision, en mettant
à jour ensemble leurs contrats, consommateurs et fixtures. La V1 publiée
fournit la première référence de compatibilité. [Protocole](../../../dev/goal-protocol.md#2-plan-et-découpage)

L’ADR-23 et ses exigences sont intégrés sur `goal/g0004-m3@d821da4`. M3 intègre la création directe MySQL (`900d2de`) et SQLite (`d6b4e50`). La composition SQLite réussit les essais de création, de réouverture, de refus sur catalogue divergent, de restauration et du worker natif. Les validations sur `dev`, le profil d’exploitation MySQL distant et la parité complète restent ouverts. [Suivi F002](../g0004-m3/journal.md#qualification-commune-du-schéma-courant-et-du-verdict)

M2 intègre le schéma SQLite courant sur `d128dbc`. Le contrôle Docker final couvre l’ouverture, les sauvegardes et leur restauration avec 30 tests réussis. [Suivi M2](../g0003-m2/journal.md#premier-témoin-du-schéma-courant-f002)

Sur ce catalogue, M2 intègre la publication et la révocation des
politiques de modèle dans `9ecf3e5`, puis leur application à
`AssignTask` et à l’admission dans `d4ee63b`. La composition
locale passe 132 cas et les contrôles statiques du workspace.
Depuis `149dec6`, `StartRun` exige le skill R7 et résout son contrat
dans le binding engagé. Les correctifs du verrou sont intégrés. Les
184 tests ciblés, Clippy, rustdoc et Cargo Deny passent sur l’arbre
de cette fusion. [Suivi M2](../g0003-m2/journal.md#contrat-du-skill-r7-et-dépendances-intégrés)

`c2d1107` intègre l’attestation d’affectation avant le bail et le
classement commun des invocations et des sondes. La campagne Docker
compte 192 réussites, dont deux avec le binaire worker empaqueté.
Le réveil automatique, le raccord natif et la sortie de M2 restent
ouverts. Le jalon compte toujours 13 lots acceptés sur 16. [Admission commune](../g0003-m2/journal.md#admission-commune-intégrée)

### Conduite vers la V1 commercialisable

Enchaîner les jalons du plan et qualifier chaque rapport de sortie avant de déclarer le jalon clos. Poursuivre les travaux indépendants lorsqu’une gate externe reste ouverte. La préparation à la distribution comprend les paquets macOS et Ubuntu, l’installation, la mise à jour, la restauration et les contrôles de sécurité du plan de recette. Suivre les pièces externes de signature et de release jusqu’à leur qualification.

Appliquer les [skills de Matt Pocock](https://github.com/mattpocock/skills) à chaque incrément concerné. Utiliser `tdd` pour vérifier le comportement par l’interface d’acceptation avec un cycle rouge puis vert. Consulter `codebase-design` pour les décisions d’interface. Utiliser `code-review` pour obtenir une revue indépendante de la spécification et des standards sur le candidat figé. Consigner le résultat des tests et le SHA examiné dans le journal du jalon.

À [G7](../../../dev/goal-protocol.md#7-clôture-et-rapport), combiner `retro` et `retex` en utilisant les preuves du jalon et leurs entrées de retour d’expérience.

## Critères de terminé
- [ ] Jalons M0 à M7 sortis avec rapports `qualification/m0/exit.md` .. `qualification/m7/exit.md` *(8/8 rapports rédigés et alignés sur `d68ec0ff` : 3/8 clos M0–M2, 5/8 `blocked` M3–M7 sur portes externes `EXT-*` / `GATE-GUIDED` et témoins `EV-*` restants)*
- [ ] 19 features (F001–F019) implémentées (tests `T-F…` écrits avant implémentation) et acceptées sur preuves réelles dans `qualification/evidence/` *(état courant réconcilié `d68ec0ff` : `66/240 passed`, `153/240 partial`, `21/240 not_run`, `0 failed`)*
- [ ] Scénarios de recette A–O, T, U, W, X, Y, Z passés sur doubles/runtime local (limites externes tracées sans dissimulation)
- [ ] Matrice de parité GUI/TUI/CLI (58 groupes `PAR-…`) vérifiée à 100 % *(bijection statique/registre `58/58 PAR-*`, `200/200` ops client, `108/108` cmds TUI `FUN-004` et `92/92` Vitest vertes sur `d68ec0ff` ; parité gestuelle interactive WebView OS + vrai PTY et `GATE-GUIDED` encore ouverts sous `EXT-OS` / `GATE-GUIDED`, cf. `DOC-002`)*
- [ ] Packaging macOS/Ubuntu, `unleash-update`, SBOM et conformité Apache-2.0 (`LICENSE`, `NOTICE`, `cargo deny check`) prêts *(ancres compile-time `GuiUpdaterPolicy` + workflow SHA-40 durci `SEC-006`, `unleash-update`, SBOM `1 135` composants dont `21` crates workspace, `THIRD-PARTY-LICENSES` et `source-package.py` `16/16` tests verts sur `d68ec0ff` ; signature Developer ID / notarisation / `.deb` / `EXT_OSS_ATTESTED` sous `EXT-DIST` / `EXT-OSS`)*
- [ ] Gates `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, `cargo doc -D warnings`, `cargo deny check`, `gui-renderer` et `validate.py` (`0 errors`) vertes sur `dev` poussée sur `origin` *(toutes les gates Rust Linux `pub16` + GUI Renderer `12/12 / 92/92` + `validate.py` `0 errors` vertes localement sur `d68ec0ff` ; `cargo-deny` & `Rust (macos-latest)` verts sur `776fe9b6`, à rejouer en CI GitHub Actions après intégration Pub #16 sur `dev`)*
- [x] Inventaire exact des pièces externes attendues (`EXT-GUARD`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `EXT-BROWSER`, `EXT-DOC`, `EXT-LINUX-ISOLATION`, `EXT-MYSQL`, `EXT-OS`, `EXT-OSS`, `EXT-DIST`, `GATE-GUIDED`, `gh auth`) consigné avec procédure de release prête

## Hors périmètre (sans secrets / pièces externes non fournies)
- Signature et notarisation Apple réelle (`EXT-DIST`), enregistrements OAuth Google/Microsoft officiels (`EXT-DOC`), comptes Drive/OneDrive/Notion réels (`EXT-DOC`), service AI-Guard réel (`EXT-GUARD`), qualification des profils modèles intelligents (`gpt-6.1-sol`, `claude-fable-5-2`) et push/tag/release sur `main`.

## Périmètre de livraison confirmé le 24 novembre 2026

**t0.** La V1 doit fonctionner sur le Mac Apple Silicon de Louis et être publiable en source. Les compilations et essais du banc passent par Docker. Les validations propres à Darwin passent par le runner macOS dédié et restent `not_run` tant que la preuve manque. L’archive source doit être constructible et accompagnée du SBOM et des notices prévues par ADR-14.

**t1.** La distribution des binaires, leur signature et la qualification de Linux et Windows suivent la préparation complète de la V1 source. Les bibliothèques système prennent en compte macOS Apple Silicon, Linux et Windows dès le développement. Les critères reportés restent ouverts. [Décision de reprise](journal.md#reprise-du-goal-par-louis-2128-utc--cibles-t0-et-t1-multiplateforme-dès-maintenant)

## Dépendances externes et preuves attendues
1. **GitHub Actions** — résolu le 29 novembre 2026 : la CI de `dev@34474e3a` est verte (exécution `46270479352`, cinq jobs en succès, dont Linux et macOS). Les poussées de `dev` se font désormais avec l'identifiant de la session ROOT ; aucune action de Louis n'est plus attendue.
2. **EXT-GUARD** : fournir contrat/endpoint réel AI-Guard et identifiants de test.
3. **EXT-MODEL** : fournir clés OVPT de qualification finale pour `gpt-6.1-sol` et `claude-fable-5-2` (hors campagne dev `claude-haiku-5-5` / `gpt-6-luna`).
4. **EXT-MODEL-LOCAL** : confirmer disponibilité des serveurs/poids locaux LM Studio, Ollama et llama.cpp sur machine de référence pour Q-19 (Qwen3-8B instruct Q4_K_M + embedding).
5. **EXT-BROWSER** : confirmer mise en place du couple Chrome for Testing + chromedriver épinglé (Q-18) si téléchargement réseau souhaité pour recette réelle.
6. **EXT-DOC** : fournir comptes de test et client IDs OAuth Google Drive / OneDrive + jeton Notion de test.
7. **EXT-OSS**. Le parent `4df61b4` de `task/g0008-m7/source-license-spdx` donne une archive reproductible, sans suivi interne ni chemins de poste dans les deux extraits M0 traités. Le dossier extrait rend zéro erreur et zéro avertissement. Le CycloneDX compte 3 362 relations et les notices reprennent les attributions validées. Les 26 types du protocole sont régénérés et vérifiés en Docker puis committés dans `d184e1b`. Les 10 sorties du générateur GUI attendent le SDK natif du banc. Compléter les attributions applicables, reconstruire l’archive avec l’inventaire du renderer et vérifier le lancement sur Apple Silicon. [Génération du protocole](journal.md#28-novembre--types-typescript-du-protocole-régénérés) Le runner dédié reste à rendre adressable. Le BOPI atteste l’enregistrement français de `UNLEASH COLLECTIVE TALENT` publié en 2017. Statut actuel France, recherche Madrid, examen des similarités, raison sociale OVPT et adresse de sécurité restent ouverts. Le canal privé GitHub prévu par `SECURITY.md` est actif depuis le 26 novembre. [Archive et validation](journal.md#27-novembre--extraits-m0-portables) · [Recette des types](journal.md#26-novembre--mentions-spdx-des-migrations-et-des-types-générés) · [Attributions des notices](journal.md#26-novembre--attribution-dec-du-paquet-source) · [Modules du renderer](journal.md#26-novembre--attribution-des-modules-du-renderer) · [Témoin Darwin](journal.md#26-novembre--état-de-connexion-gui-et-témoin-darwin) · [Dépouillement des registres](journal.md#26-novembre--enregistrement-français-et-recherche-madrid)
8. **EXT-DIST**. Pour la distribution binaire t1, fournir l'adhésion et le certificat Developer ID OVPT, Hardened Runtime + notarisation, Authenticode Windows, `.deb` Ubuntu ainsi que les ancres compile-time Ed25519 de l'updater (`UNLEASH_RELEASE_MANIFEST_URL` / `UNLEASH_RELEASE_PUBLIC_KEY_HEX` — `SEC-006`).
9. **EXT-LINUX-ISOLATION & EXT-MYSQL & EXT-OS & GATE-GUIDED**. Qualifier `bwrap --unshare-net --seccomp <fd>` + `EgressUnixBridge` sur hôte/VM Linux nu autorisant les user namespaces (`EXT-LINUX-ISOLATION`), exécuter les `23` tests `t_f002_mysql_*` contre un serveur MySQL 8.4 TLS (`EXT-MYSQL`), qualifier dialogue natif GUI, WebView OS, `VoiceOver`/`Orca`, `launchd`/`systemd --user` et `Rust (macos-latest)` sur `d68ec0ff` (`EXT-OS`), puis mener les `5` sessions GUI + `3` TUI non-développeurs et la validation esthétique de Louis (`GATE-GUIDED`).

## Plan du programme (Sous-goals)
| Sous-goal | Jalon | Objectif | Rapport de sortie | Statut |
| --- | --- | --- | --- | --- |
| g0001-m0 | M0 | Workspace Cargo, contrats partagés (domain, protocol, testkit) & 5 spikes (SQLite, UI, Runtime, Contrats/Connaissance, Navigateur) | `qualification/m0/exit.md` | done |
| g0002-m1 | M1 | Cœur durable & autorité locale : F001, F002 complet, F017 broker interne, squelette F018 | `qualification/m1/exit.md` | done |
| g0003-m2 | M2 | Exécutions, router modèles API/locaux & processus : F003, F011, F012 | `qualification/m2/exit.md` | done |
| g0004-m3 | M3 | Workflows, contrats, compétences, hiérarchie & automatisations : F005, F008, F006, F007, F004, F019 | `qualification/m3/exit.md` | blocked |
| g0005-m4 | M4 | Travail réel dans les repositories : F010, F009, enrichissement F016 | `qualification/m4/exit.md` | blocked |
| g0006-m5 | M5 | Expérience complète & connecteurs : F013, F014 (10 espaces), F015 (10 espaces), F016, parcours guidé Q-20 | `qualification/m5/exit.md` | blocked |
| g0007-m6 | M6 | Sécurité, isolation `strict` Q-05 et adaptateur AI-Guard F017 | `qualification/m6/exit.md` | blocked |
| g0008-m7 | M7 | Recette A–Z, F018 pannes/restauration, `unleash-update`, packaging macOS/Ubuntu, SBOM, OSS | `qualification/m7/exit.md` | blocked |

## Résultat
M0 est clos. M1 a été publié sur `origin/dev@8598866` avec 369 tests Rust, 7 tests renderer et les contrôles locaux verts. Le retrait physique et Git de t02 est vérifié le 23 novembre. La CI distante reste ouverte sur le correctif publié en `b7c73bb`. M2 compte 13 lots intégrés sur 16 sur `goal/g0003-m2`. V014 prépare l’entrée durable et `5f251ad` intègre son exécution IPC. Le vrai PTY est repris après perte de l’ACK lors du test C5, et le daemon nominal expose la séquence confirmée depuis le reçu natif. `a6a3968` ajoute l’envoi binaire par la CLI, vérifié sur les vrais binaires et après reprise. La campagne locale passe 637 tests Rust et trois essais CLI distincts sans échec. Les autres opérations du terminal, les sondes fournisseur, la preuve runtime de charge mixte et la matrice Q-19 restent ouvertes.

Le 20 novembre, la branche M2 a intégré le passage de l'admission au worker Rust (`23b71c0`), le rattachement de la preuve historique de retrait (`64ea50c`), la commande CLI `process release` (`11956c7`) et la lecture versionnée `provider show` (`de49a2b`). La campagne de 53 tests vérifie notamment le raccord ordonnanceur → worker. La préparation de la génération Ollama et son corps exact sont testés localement et attendent la liaison durable d'autorisation et la revue. Les [actions de clôture de M2](../g0003-m2/goal.md#actions-de-clôture-ouvertes) donnent les dépendances qui maintiennent les lots ouverts.

État de livraison le 20 novembre : 1 jalon sur 8 formellement clos. La qualification locale de M1 est disponible dans [son rapport](../../../../qualification/m1/exit.md) et le SHA publié connu est `8598866`. La vérification de la CI de ce SHA reste ouverte après HTTP 404. Sur M2, les changements locaux précités sont intégrés dans la branche du jalon, toujours à 13 lots sur 16. Les travaux F003, F011 et F012 suivent chacun leur prochaine preuve d'acceptation.

Le 22 novembre, Git confirme `origin/dev@b7c73bb`. Le commit corrige le workflow de validation du socle M1. Les mêmes entrées de produit conservent leurs preuves locales, et la CI GitHub reste à observer après les lectures HTTP 404 de ce commit. [Journal M1](../g0002-m1/journal.md#report-du-correctif-du-workflow-de-validation-sur-dev).

Le 21 novembre, `244e4a4` intègre `provider set` et les corrections Linux sur la branche M2. Le chemin CLI → daemon configure et révise un profil local de fixture. Sur le même arbre, 808 tests Rust passent sous Docker au parallélisme par défaut et 26 restent ignorés. M2 compte 13 lots intégrés sur 16. Les validations natives macOS restent à qualifier sur un runner dédié.

Le 23 novembre, M3 intègre localement `87f47ec`, une première tranche indépendante qui affiche la version engagée et l’état durable d’un run par `GetRun` dans Workflows. Les résultats renderer sur fixture sont acceptés. Les preuves Tauri avec daemon, TUI et moteur restent ouvertes. M2 conserve les priorités F003, F011, F012 et Q-19. La V1 compte un jalon clos sur huit. [Journal M3](../g0004-m3/journal.md)

M3 intègre ensuite le contrat de lecture `ListRuns` en `6f33247`. Sept tests documentaires passent et le dossier exact est approuvé par les deux revues. Le raccord Store/daemon et l’exercice dans les clients restent ouverts. [Journal M3](../g0004-m3/journal.md#23-novembre-2026--f005-contrat-de-découverte-des-runs)

Le 24 novembre, le contrôle documentaire R7 rend zéro erreur et zéro avertissement. M3 dispose des candidats locaux `f5c87b9` pour le premier essai IPC et `face239` pour la régression du renderer composé. M2 conserve le candidat F012 `b103442` séparé du reste des travaux. Les nouveaux essais restent à exécuter. La clôture des deux anciens worktrees Antigravity et de leurs branches est vérifiée après conservation des deux préimages F018. Docker Desktop reste bloqué sur `stopping` et GitHub Actions n’expose pas la CI M1 avec les accès courants. Un jalon sur huit est clos. [Suivi courant](../../current-state.md)

M3 intègre le contrat F006 de brouillon et validation en `966fa7d`. M4 démarre par le contrat F010 de lecture des worktrees en `fd72e00`, sur la base M3. Les deux intégrations locales couvrent les schémas et les fixtures. Leurs essais Docker restent `not_run`. [Fiche M3](../g0004-m3/goal.md) · [Fiche M4](../g0005-m4/goal.md)

Le 24 novembre au soir, le banc Docker est rétabli et reproductible (image, conteneurs isolés, scripts). Deux références y sont mesurées : sur `goal/g0005-m4@37d4431`, renderer et rustdoc verts, `fmt` vert, Clippy rouge (16 erreurs dans un module de test du daemon), tests rouge (847 réussis, 7 échecs, 28 ignorés) ; sur l'instantané du WIP, `fmt`, Clippy et construction des tests rouges. Le WIP non commité est découpé en dix commits par lot sur `task/g0003-m2/green-line@1e0d396` et trois rédacteurs le corrigent en parallèle (lot noyau, lot F012, avis npm du renderer : 2 avis critiques et 3 modérés sur la chaîne de test). L'écart mesuré est de 71 tests du dossier rattachés à du code sur 239 et de 37 preuves enregistrées. Le premier audit de sécurité (profil quick, ciblé) est clos : aucune vulnérabilité confirmée, 4 pistes à valider, 3 candidats réfutés, 19 unités de couverture différées. La CI distante reste le premier prérequis manquant : `gh` répond 401 et 404. Le programme repasse `in_progress` ; un jalon sur huit est clos. [Journal](journal.md#24-novembre-2026--reprise-root-zcode-banc-docker-rétabli-premiers-résultats-réels)

Le 27 novembre, M3 intègre la persistance du rapport F006. M4 intègre la visite du registre projet F009 puis la relecture de la page sur socket après redémarrage. La composition M2 intègre l’éligibilité F003 et le renderer M5 passe sur les quatre largeurs et les deux thèmes. Les contrôles macOS du SHA courant de `dev`, la CI distante et le verrou SMB de M2 restent ouverts. [Suivi des travaux](../../current-state.md) · [Renderer M5](journal.md#27-novembre--renderer-m5-sans-débordement-aux-quatre-largeurs)

M2 réunit F003 et F012 sur `compose-dev@0b4e804`, avec 165 essais Docker et lints verts. `c6e1c3f` ajoute la continuation F012 sur fixture, avec 11 essais du module et lints sur ce nouvel arbre. En parallèle, M3 intègre la lecture du rapport après redémarrage en `a1cb14f` puis la tranche de normalisation v1 en `d92fafa`. M4 qualifie les deux cas Git de fixture sur `b332ae3`. Quatre worktrees intégrés sont retirés, avec vérification sur disque et dans Git. Le registre compte 18 worktrees. V1 reste à un jalon clos sur huit et la branche canonique M2 à 13 lots intégrés sur 16. [Suivi des travaux](../../current-state.md)

Le 28 novembre, deux lots indépendants sont préparés en parallèle puis intégrés sur M3. `3bfac52` conserve SQLite par défaut et refuse la sélection MySQL tant que l’adaptateur est indisponible. `e5e5e6e` rattache la collecte d’un résultat JSON de fixture à sa tentative durable. Chaque lot passe trois essais Docker ciblés et les contrôles Rust applicables. Le serveur MySQL de fixture et la production d’un résultat métier restent les deux axes suivants. [Journal M3](../g0004-m3/journal.md#28-novembre--collecte-du-worker-et-choix-du-stockage)


Le 28 novembre, M3 intègre la préparation durable de la tâche épinglée en `6d76f74` puis sa remise au worker en `1a3c19c`, avec 34 tests Store et six tests de canal verts dans Docker. En parallèle, le candidat MySQL `92d4d39` passe sept tests du Store, dont trois sur une base TLS locale, ainsi que les lints. La porte des dépendances reste ouverte et l’exécution du skill attend sa résolution depuis le plan engagé. [Suivi M3](../g0004-m3/goal.md)

Le 28 novembre, M3 intègre l’adaptateur MySQL du Store en `c829492` (29 cas ciblés et contrôle complet des dépendances) puis la lecture du skill épinglé en `f1f573c` (38 cas ciblés). Les deux profils partagent le même banc Docker. Le prochain témoin MySQL vérifie l’écrivain unique. Le prochain raccord F005 transporte le skill vers le worker. La sélection MySQL du daemon et la clôture des jalons restent ouvertes. [Suivi M3](../g0004-m3/goal.md)

Le 28 novembre, Astra 6.2 Max rapproche les versions locales M2 avec le candidat `ea15d38`. Sur 47 chemins produit, 24 sont déjà couverts et 3 variantes F003 ont été tranchées à l’aide de deux tests SQLite verts. ROOT conserve les versions locales et réconcilie les 20 écarts restants avant l’intégration. Pendant ce diagnostic, M3 intègre en `abcc378` le témoin d’exclusivité MySQL et de succession ordonnée, vérifié sur une base TLS de fixture dans Docker. [M2](../g0003-m2/journal.md#rapprochement-textuel-des-six-fichiers) · [M3](../g0004-m3/journal.md#exclusivité-du-writer-mysql-vérifiée-et-intégrée)

Le rapprochement M2 couvre désormais 45 des 47 chemins examinés. Les 21 résultats Store de placement F012 et les trois résultats du routeur passent sur `ea15d38` dans Docker. Les deux variantes retenues pour la suite et le verrou SMB gardent l’intégration ouverte. [Suivi M2](../g0003-m2/journal.md#conservation-des-témoins-locaux-f003-et-f012)

M3 intègre en `54cc924` le passage du Store MySQL de `Recovering` à `Ready` et la vérification du parent lors de la relecture. Sept essais sur MySQL TLS de fixture, seize unitaires et les contrôles Rust passent sur l’arbre exact dans Docker. La sélection MySQL par le daemon et la vérification sur un serveur distant restent ouvertes. [Preuves M3](../g0004-m3/journal.md#fin-de-reprise-mysql-qualifiée-et-intégrée)

Astra 6.2 Max résout la variante de libération du canal Ollama sur la composition M2 à `7ec7b62`. Le test ciblé, les 95 unitaires du routeur, Rustfmt et Clippy strict passent dans Docker. Le rapprochement atteint 46 chemins sur 47. Le témoin terminal et le verrou SMB gardent l’intégration du jalon ouverte. [Preuves M2](../g0003-m2/journal.md#libération-du-canal-ollama-qualifiée)

M3 intègre en `1470855` l’initialisation SQLite des trois principaux de démarrage dans une transaction. Les six cas daemon et seize unitaires Store passent dans Docker. Le port MySQL des mêmes inscriptions et le raccord de démarrage restent ouverts. [Preuves M3](../g0004-m3/journal.md#initialisation-des-principaux-intégrée)

M3 intègre l’initialisation atomique des principaux MySQL en `60cc2ad`. Docker vérifie le cas renforcé sur MySQL TLS de fixture, un ensemble de sept régressions, 17 unitaires et les contrôles Rust ciblés. Le raccord au daemon et l’exposition du serveur distant restent à qualifier. Astra 6.2 Max a isolé le producteur manquant de F003 dans M2. Les deux témoins rouges distinguent l’absence d’attestation d’une liste explicitement vide. [MySQL](../g0004-m3/journal.md#principaux-mysql-qualifiés-et-intégrés) · [F003](../g0003-m2/journal.md#attribution-du-verrou-et-poursuite-de-f003)

M3 intègre aussi le lecteur du permis V3 en `53b5739`. Neuf cas passent dans Docker et le daemon compile sur les sources de composition. L’émission du permis côté daemon reste ouverte. Le dossier emploie ADR-21 pour la proposition MySQL, avec validation complète réussie. [Qualification du lecteur](../g0004-m3/journal.md#compilation-du-lecteur-v3-avec-le-daemon-de-m3) · [Dossier](../g0004-m3/journal.md#numéro-distinct-pour-la-proposition-mysql)

M3 intègre l’émission du skill épinglé en `f06f04c`, l’entrée en reprise F002 en `e7cb60a`, le contrôle de forme F008 en `2ab97c5` et la migration MySQL avec reclassement des baux en `b24aad9`. Docker valide douze cas sur V3, huit de reprise, cinquante sur la composition de sortie et dix-huit sur SQLite et MySQL TLS pour la migration et le classement. Le verdict durable de clôture, la parité et le profil public MySQL distant restent ouverts. [V3](../g0004-m3/journal.md#livraison-du-skill-épinglé-intégrée-à-m3) · [F008](../g0004-m3/journal.md#contrôle-de-forme-f008-intégré-à-m3) · [Migration MySQL](../g0004-m3/journal.md#migration-v5-et-reprise-des-baux-intégrées-à-m3)

Astra 6.2 Max corrige deux blocages F003 au tour de sélection, une affectation sans inventaire puis une référence de manifeste retirée après attestation. Le relais F012 partage le filtre des candidats et conserve la priorité du contrôle. Les deux nouveaux témoins et les suites de compatibilité passent sur la composition `ae5e0f5`, 66 cas Docker, lints et revues. M2 reste à 13 lots intégrés sur 16 et le verrou SMB reste sans propriétaire établi. [Composition M2](../g0003-m2/journal.md#classement-f012-qualifié-sur-la-composition)

M3 intègre le résultat privé du worker sur `a805b6a`, avec quinze tests et les lints dans Docker. Le parcours privé MySQL `608986e` passe la lecture de projets sur socket. La revue demande encore de borner l’arrêt avec une lecture en cours. M4 intègre la décision et le rejeu F009 sur `2bd709e`, après 33 cas sur la composition et le rejeu de la garde finale. [M3](../g0004-m3/goal.md) · [M4](../g0005-m4/journal.md#décision-v030-intégrée-à-m4)

M3 intègre la publication du skill v2 et la préparation du run sur `c5654b1`. Neuf cas IPC et les lints passent sur le commit intégré. Le test de lecture F009 atteint désormais le reçu durable au-delà de la trame, puis observe un refus de l’opération encore absente. M2 reproduit le refus F012 avec une tentative démarrée et la fermeture SQLite correcte. ROOT affecte séparément les corrections MySQL, F009 et F012 et le test de démarrage F005. [F006](../g0004-m3/journal.md#publication-du-skill-v2-intégrée) · [F009](../g0005-m4/journal.md#lecture-du-reçu-par-blocs) · [F012](../g0003-m2/journal.md#première-exécution-du-témoin-f012-sur-sqlite)

M3 intègre la reprise d’une création de projet MySQL en `b1746ce`, avec sept essais TLS et deux régressions SQLite. M4 intègre en `c6ff4f4` le contrôle de la lecture à partir du bloc suivant après une suspension, avec neuf essais Docker. La composition privée du worker F005 franchit l’affectation et isole un conflit de révision à l’ordonnancement. La CI distante, les contrôles natifs Darwin et le verrou SMB du checkout principal restent ouverts. [MySQL](../g0004-m3/journal.md#création-et-fermeture-mysql-intégrées) · [Worker](../g0004-m3/journal.md#composition-f005-prête-pour-le-banc) · [M4](../g0005-m4/goal.md)

Le correctif F012 avance sur `compose-dev@abee156` après 38 essais Docker, le formatage et Clippy strict. Le candidat CLI `b852ed2` passe quatre essais, dont l’arrêt de `watch` avec un pipe saturé. La gestion d’un pipe déjà non bloquant et les contrôles Rust restent à terminer avant intégration. [F012](../g0003-m2/journal.md#reprise-f012-intégrée-à-la-composition) · [CLI](journal.md)

La composition M5 `a80818e` reprend les commandes génériques CLI sur le jalon M4. Deux essais `watch`, trois essais de rejeu, formatage, Clippy et les aides du binaire passent dans Docker. Le témoin F015 `a80ae15` passe sur le vrai daemon SQLite après perte d’une réponse engagée. Sol remet les bornes et le formatage en `43326d7`, à qualifier sur ce SHA. Le jalon M5 garde ses critères et son ordre de sortie. [Travaux CLI](journal.md)

Le 28 novembre, l’écriture Git reprend sur la copie principale de M2 après déplacement du verrou abandonné autorisé par Louis. Le transport de génération Ollama est intégré sur `e9266ff`, avec 98 tests verts dans Docker et les contrôles Rust. L’état du travail local hors périmètre est identique. M2 reste à 13 lots acceptés sur 16. [Reprise Git](../g0003-m2/journal.md#28-novembre--écriture-git-rétablie-sur-la-copie-principale) · [Intégration M2](../g0003-m2/journal.md#28-novembre--port-du-transport-ollama-intégré)

M4 intègre le schéma SQLite courant sur `d3b14e4`, avec cinq tests de restauration et les contrôles Rust. M3 intègre l’exécution du skill natif sur `250288d`, avec 19 tests dont le worker réel de fixture. M2 poursuit le port Store du résultat de génération. La CI hébergée de M1 attend l’autorisation du workflow manuel sur la branche par défaut. [M4](../g0005-m4/journal.md#28-novembre--schéma-sqlite-courant-intégré) · [M3](../g0004-m3/journal.md#28-novembre--exécution-du-worker-f005-intégrée) · [CI M1](../g0002-m1/journal.md#28-novembre--intervention-nécessaire-pour-la-ci-de-m1)

Le 29 novembre, M3 intègre la clôture native F008 sur `2d372f9` avec quatre tests et les contrôles Rust ciblés, puis rend le checkout emprunté. F012 passe huit essais sur le raccord avec transport de fixture et reprend un échec certain de permis. F010 passe le nominal et la reprise après interruption, avec le rejeu du refus certain en correction. Les validations partagent l’image et les volumes Docker. Quatre anciens bancs et leurs volumes privés sont retirés après contrôle. La V1 compte un jalon clos sur huit et M2 conserve treize lots intégrés sur seize. [Travaux M2–M4](journal.md#suite-des-travaux-m2-m3-et-m4) · [Dernier retrait Docker](journal.md#qualification-du-retrait-du-banc-arrêté-m5tui)

La reprise M2 qualifie le refus d’un placement Ollama expiré sur le candidat `5f05c59`. Docker confirme 150 cas, Rustfmt et Clippy strict. La composition avec le WIP M2 et la preuve Darwin restent ouvertes. Le port SQLite F002 est borné au catalogue M2 et à ses consommateurs. Deux autres bancs arrêtés et leurs volumes privés ont été retirés. Git compte 17 worktrees et 67 branches locales. M1 attend toujours une exécution Actions au SHA publié. [Reprise M2](../g0003-m2/journal.md#29-novembre--reprise-du-refus-de-placement-f012) · [Contrôles Git et Docker](journal.md#29-novembre--réconciliation-git-et-bancs-de-reprise)

Le 29 novembre, ROOT (session ZCode) reprend la gouvernance après trois jours de travaux d'une autre session. La CI de `dev` n'avait jamais démarré parce que les poussées de `dev` de cette session ne créaient pas d'événement de workflow ; le workflow, le dépôt et les runners Linux et macOS étaient sains. Le correctif des dépendances est porté sur `dev@34474e3a` ; la première exécution de CI de `dev` est verte sur ses cinq jobs. **M1 est clos** : la V1 compte deux jalons clos sur huit. [Journal M1](../g0002-m1/journal.md#29-novembre--ci-de-dev-verte-jalon-clos)

Le même jour, tout le travail non commité du dépôt a été mis à l'abri (instantanés `refs/wip/*-20261129T*`), l'état de gouvernance du programme — qui n'existait que dans le checkout principal — est consigné dans Git, et 75 références ont été poussées sur le dépôt privé de GitHub comme sauvegarde hors partage. [Journal](journal.md#29-novembre--reprise-de-gouvernance-par-root-session-zcode)

## Réconciliation du 29 novembre 2026

La lignée M3 (`goal/g0004-m3@42b39952`, jalon M3) est fusionnée dans la lignée intégrée (`task/g0000-v1/integrate-m2@70d38d62`) sur la branche `task/g0000-v1/reconcile-m3`, par l'intégrateur-expert `r3` (fusion `d7bf88ee`, corrections jusqu'à `96cb5ba6`), sous le régime du schéma courant, seul (ADR-23). Les statuts du plan ci-dessus ne changent pas avec la réconciliation ; l'intégration de la branche sur `dev` reste la décision de ROOT. Tableau « fichier → décision → motif », gates de la tête, tests réécrits et questions `Q-R3-n` : `.claude/evidence/g0000-v1/reconcile-m3/REMISE.md`.

## Suite M2 (30 novembre 2026)

Le 30 novembre, ROOT (Antigravity) reconstruit le banc Docker partagé (avec registre hors ligne SQLx), rétablit la CI `dev` 5/5 au vert sur la publication n° 5 (`3f821942`, exécution `46507656945` incluant `Rust (macos-latest)`), puis publie la publication n° 6 (`c7213412` : réveil automatique F003 `REQ-AGENT-011`, skills Matt Pocock dans `.agents/skills/`, flux cloud F012-C S1–S3, `unleash dev seed` et retrait complet de l'héritage `no-legacy-store` schéma 23 ; 11/11 gates Docker vertes, 1 025 tests + 30 tests de fixture, 0 échec) et clôture M2 (`dev@e4b6c702` : `remote-placement`, `f011-close`, `f003-close`, `f012-context-v2`, 11/11 gates Docker). Décision consignée pour `unleash dev seed` : l'écart « sans workflow ni run » est accepté jusqu'à l'exposition publique de la publication de workflow (réconciliation M3+M4 sur M2 final). [Journal](journal.md#30-novembre-2026-2130-utc--ci-5-verte-55-et-publication-n-6-sur-dev-c7213412)

## Socle technique V1 vérifié 5/5 en CI et qualification M3–M7 (1er décembre 2026)

Sur `origin/dev@f4122395e4fc45180173c4296d53972e8767bb90` (exécution CI GitHub Actions [`46656756009`](https://github.com/Needdoliprane/unleash/actions/runs/46656756009), `5/5` jobs `success`), le socle technique V1 complet est intégré et vert en CI :
- **Rust (`ubuntu-latest` + `macos-latest`)** : `1 526` tests campagne + `43` fixture sur Ubuntu (`1 558` campagne + `47` fixture sur macOS ARM64), `0` échec ; **`204 / 204`** opérations IPC routées sur vrai daemon UDS (`t_v1_ipc_204_completeness`) ; **`58 / 58`** groupes `PAR-…` et `200 / 200` opérations client à parité (`t_v1_parity_58_groups`) ; schéma SQLite ADR-23 `CURRENT_SCHEMA_VERSION = 33` (`136` tables `STRICT`, `t_v1_schema_complete`).
- **GUI Renderer & Dépendances & Dossier** : `9` suites / `73` tests Vitest (`typecheck`, `eslint`, `vite build`, zéro dérive `ts-rs`), `cargo deny check` vert, `validate.py` à `0 errors, 0 warnings` (`33` unittest).
- **Packaging & Updater** : `unleash-update` (`20` tests), `GuiUpdaterPolicy` & `secret_bridge` (`KeyringPort`), SBOM CycloneDX 1.5 (`1 134` composants) et `THIRD-PARTY-LICENSES`, `tools/source-package.py` (`16` tests packaging/SBOM), workflow `.github/workflows/release-package.yml` candidat non signé.
- **Preuves `EV-*.json` et rapports M3–M7 (`INV-048` / `INV-026`)** : `136 passed, 104 not_run, 0 failed` sur les `240` exigences (`82` `passed` + `99` `not_run` générés pour M3–M7 depuis les journaux `46656756009`), rapports [`qualification/m3/exit.md`](../../../../qualification/m3/exit.md) .. [`qualification/m7/exit.md`](../../../../qualification/m7/exit.md) et [`RETEX-016`](../../../dev/retours-experience.md#retex-016--portabilité-xnu-macos-drivers---ignored-et-motifs-de-revue-wave-3b).
- **Portes externes et compléments restants avant release V1** : `EXT-GUARD`, `EXT-DOC`, `EXT-LINUX-ISOLATION` (userns Linux hôte nu), `EXT-MYSQL` (`23` tests `t_f002_mysql_*`), `EXT-OS` (dialogue natif GUI de saisie de secret hors TTY, WebView OS, `VoiceOver`/`Orca`, `ext4`, `launchd`/`systemd --user`), `EXT-DIST`, `EXT-OSS`, `EXT-BROWSER`, `EXT-MODEL`, `EXT-MODEL-LOCAL`, `GATE-GUIDED` (`5` sessions GUI + `3` TUI non-développeurs + validation esthétique de Louis), plus la couverture nominative des `21` `EV-*` encore `not_run` et sous-clauses `partial`.

## Remédiations d'audits W1–W3, AIFM Tranche 1, `SEC-006` et réconciliation `DOC-001..005` (`d68ec0ff` — 3 décembre 2026)

Sur `goal/g0009-audit/pub16@d68ec0ffb6ec76f8132fa4f43492fec42805d255` (vagues W1–W3 issues des 3 audits indépendants, fusion AIFM Tranche 1 `e51ad22e`, `SEC-006` `fadd9e2d`, stabilisation CI #15 `d68ec0ff` et vague `W3C`) :
- **Remédiations cœur & sécurité** : drainage/arrêt workers avant restauration + `ReadOnlyRecovery` (`t_audit_w1a_restore_workers` `9/9`), `FUN-008/009/010` + rétention `restore-barrier.json` (`t_audit_w1d_reliability` `3/3`), compilateur d'intention (`t_audit_w2a_intent_compiler` `7/7`), délégation directe N+2→N & borne 8 tours (`t_audit_w2b_hierarchy_progress` `9/9`), contrats scellés & parseurs `JUnit`/`Go test -json` (`t_audit_w2c_contract_truth` `17/17` + `t_audit_w2c_worker_contracts` `10/10`), PKCE/revalidation OAuth (`t_audit_w2d_connectors_oauth` `4/4`), câblage Linux `bwrap --unshare-net --seccomp <fd>` + pont UDS↔TCP dans `QualifiedHostIsolationProbe`/`unleash-process-host` (`t_audit_w3a_strict_isolation` `17/17`), `HttpGuardAdapter` HMAC + rédaction SQLite + `OsNativeKeyring::detect_default()` (`t_audit_w3b_guard_redaction` `3/3`, `t_audit_w3b_keyring` `5/5`), UX/parité TUI (`t_audit_fun002_fun004` `9/9`, `t_audit_w3e_ux_tui` `7/7`), UX/anti-reçu-synthétique GUI (`12/12` fichiers / `92/92` tests Vitest), correction budgets/replay `t_audit_w3f_bughunt` (`11/11`) et `DOC-005` dans `e2e_v1_parcours_q20`.
- **AIFM Worker Pull Tranche 1 (`ADR-24`) & `SEC-006`** : crate autonome `unleash-aifm-bootstrap` (`14` unitaires + `12` tests `t_g0010_aifm_worker_pull` dont CLI binaire `--ignored` = `26/26`), ancres compile-time `GuiUpdaterPolicy::from_compile_time_env` (`3` unitaires `update_bridge::tests`) et `.github/workflows/release-package.yml` durci SHA-40 fail-closed (`16/16` tests packaging/SBOM, SBOM `1 135` composants dont `21` crates workspace).
- **Vérification Docker `pub16` sur `d68ec0ff` & réconciliation `240` `EV-*.json`** : `fmt`, `clippy -D warnings`, `doc -D warnings`, `build` 4 binaires verts ; campagne **`1 769 passed, 0 failed, 79 ignored`** (`248` suites) + `--ignored` **`44 passed, 0 failed`** + fixtures ciblées (`fix-f003` `11`, `fix-g0010` `1`, `fix-w3b` `3`) ; réconciliation honnête des `240` preuves : **`66 passed, 153 partial, 21 not_run, 0 failed`** (`1 500` références de tests uniques vérifiées), mise à jour de `qualification/m3..m7/exit.md` et consignation de [`RETEX-017`](../../../dev/retours-experience.md#retex-017--contre-audits-indépendants-v1-anti-surrevendication-des-preuves-et-durcissements-w1w3). `Rust (macos-latest)` et `cargo-deny` restent à confirmer en CI GitHub Actions après intégration sur `dev`.

