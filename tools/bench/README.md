# Banc Docker de qualification

Le dépôt est sur un partage SMB et sa toolchain Rust est épinglée ; Tauri 2 exige GTK 3 et WebKitGTK. Le banc exécute les contrôles Rust et renderer du dépôt dans Docker, sur une révision Git, dans un conteneur sans réseau, avec un journal par contrôle. Il met en œuvre la règle [« Exécution locale dans Docker »](../../.claude/rules/rust.md#exécution-locale-dans-docker).

## Fichiers

| Fichier | Rôle |
| --- | --- |
| `Dockerfile` | Image : `rust:1.94.1-bookworm`, composants `rustfmt`, `clippy` et `rust-src`, dépendances système de la CI, Node 22, pnpm et son magasin préchargé pour les verrous du renderer donnés à `build.sh`. |
| `build.sh` | Assemble le contexte sous `.claude/cache/bench/image`, à partir de Git, puis construit l’image. |
| `bench.sh` | Crée et sonde un conteneur, transfère une révision Git ou un paquet source, puis lance un contrôle borné avec son journal. |
| `bench-qualify.sh` | Contrôle le prévol et lance une commande courte sur une source préparée. Vérifie le commit et le marqueur terminal. |
| `reconcile-orphan.sh` | Réconcilie un `unleashd` orphelin laissé par un test dans le banc commun, seulement si le verrou est libre, qu’aucun contrôle ne tourne et que le démon a docker-init pour parent. |
| `gates.sh` | Enchaîne les contrôles de la [CI](../../.github/workflows/ci.yml) sur une source déjà transférée, puis l’étape des [tests à binaires de fixture](#tests-à-binaires-de-fixture). |
| `renderer-module-inventory.mjs` | Construit le renderer avec sa configuration Vite et associe ses modules Rollup aux empreintes des chunks JavaScript écrits. |
| `WRITER-KIT.md` | Règles et commandes d’un agent qui écrit dans un worktree. |

Les scripts se lancent par `sh tools/bench/<script>` : le dépôt ne pose pas de bit exécutable (`core.fileMode false` sur SMB).

## Prérequis

- Docker Desktop lancé. Les scripts utilisent son contexte `desktop-linux` et son socket `$HOME/.docker/run/docker.sock`.
- `git`, `curl` et `timeout` de GNU coreutils, que macOS ne fournit pas.
- `shasum` pour le contrôle d’un paquet source sur l’hôte.
- Un registre Cargo sur l’hôte, `$HOME/.cargo/registry`, qui contient déjà l’index et les crates de `Cargo.lock`. Le banc le monte en lecture seule et ne le remplit jamais.
- L’image, construite par `build.sh`.

## Banc commun

Depuis tout worktree, le sélecteur `shared` désigne ces ressources Docker déjà préparées.

| Ressource | Valeur |
| --- | --- |
| Conteneur | `unleash-bench-m4b-20261125` |
| Image locale | `unleash-bench:1.94.1-bookworm-20261124` |
| Volume sur `/cargo-home` | `unleash-bench-unleash-bench-m4b-20261125-cargo-home` |
| Volume sur `/cargo-target` | `unleash-bench-unleash-bench-m2-20261124-target` |

`create shared` réutilise le conteneur en marche avec sa configuration effective. Si le conteneur est arrêté ou sa configuration différente, l’appel échoue. Si le nom est libre, cette commande explicite le recrée avec l’image locale et les deux volumes existants. Les options CPU et mémoire s’appliquent à cette création. Chaque commande `shared` vérifie l’identifiant d’image, les deux montages de volumes en écriture et le registre de l’hôte en lecture seule.

```sh
root=$(dirname -- "$(git rev-parse --path-format=absolute --git-common-dir)")
B="$root/tools/bench/bench.sh"
sh "$B" create shared
sh "$B" preflight shared
UNLEASH_BENCH_SOURCE_SHA=$(git rev-parse --verify 'HEAD^{commit}') || exit 1
export UNLEASH_BENCH_SOURCE_SHA
sh "$B" source shared "$label" "$UNLEASH_BENCH_SOURCE_SHA"
sh "$B" cargo shared "$label" "$log" 900 fmt --all -- --check
```

Choisir un label propre au chantier et un journal dans son pack de preuves. Après le commit suivant, actualiser `UNLEASH_BENCH_SOURCE_SHA` et employer `resync` sur le même label. Le transfert et chaque contrôle prennent le même verrou. Le SHA complet est obligatoire pour les contrôles `shared`. Il est comparé sous le verrou avant toute exécution. ROOT coordonne le prévol, les inspections par `shell` et le retrait des ressources après leur dernier usage.

Pour `cargo`, `renderer` et `run`, `shared` applique `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_TEST_DEBUG=0` et `CARGO_PROFILE_DEV_DEBUG=0`. Ces valeurs réutilisent les profils de campagne et évitent d’alimenter le cache incrémental. Une séance de diagnostic peut surcharger une valeur dans la commande invitée, par exemple `run shared "$label" "$log" 900 env CARGO_INCREMENTAL=1 cargo +1.94.1 check --locked --offline`.

### Registre hors ligne pour les arbres avec SQLx

Si `Cargo.lock` contient `name = "sqlx"`, les commandes Cargo utilisent le registre verrouillé déjà provisionné sous `/cargo-home/unleash-f002-mysql-locked` dans le volume commun. Le fichier `source-config.toml` sélectionne l’index qui contient SQLx. Définir aussi `CARGO_HOME` pour que Cargo extraie les archives dans la partie inscriptible du même volume.

Après le transfert du SHA et la préparation du renderer, exécuter le test du mandat avec ces deux paramètres.

```sh
registry=/cargo-home/unleash-f002-mysql-locked
UNLEASH_BENCH_SOURCE_SHA="$sha" sh "$B" run shared "$label" "$log" 3600 \
    env CARGO_HOME="$registry/cargo-home" cargo +1.94.1 test --locked --offline \
    --config "$registry/source-config.toml" -p "$crate" --lib "$filter" -- --exact
```

Appliquer les mêmes paramètres aux builds et aux contrôles Clippy de cette révision. Tous ces worktrees conservent le même `/cargo-target` et la même image. Pour les arbres dont le verrou ne requiert pas SQLx, garder le registre par défaut afin de réutiliser leurs dépendances déjà compilées.

## Banc nommé explicitement

Depuis la racine du dépôt ou du worktree.

```sh
# 1. Image : seule étape qui accède au réseau. Les verrous du renderer sont lus dans Git.
UNLEASH_BENCH_LOCK_REVISIONS="<révision-1> <révision-2>" sh tools/bench/build.sh [étiquette]

# 2. Conteneur, puis prévol. Le volume de compilation est facultativement partagé.
export UNLEASH_BENCH_IMAGE=unleash-bench:<étiquette>
export UNLEASH_BENCH_TARGET_VOLUME=unleash-bench-<volume-partagé>   # optionnel
sh tools/bench/bench.sh create <conteneur> --cpus 1 --memory 4g
sh tools/bench/bench.sh preflight <conteneur>

# 3. Révision commitée (une fois), puis révision suivante
sh tools/bench/bench.sh source <conteneur> <label> <sha>
sh tools/bench/bench.sh resync <conteneur> <label> <sha>
sh tools/bench/bench-qualify.sh <conteneur> <label>

# 4. Après chaque transfert : le rendu du renderer, que le crate de la GUI exige
sh tools/bench/bench.sh renderer <conteneur> <label> <journal>.log 1800 install --frozen-lockfile --offline --store-dir /opt/pnpm-store
sh tools/bench/bench.sh renderer <conteneur> <label> <journal>.log 1800 run build

# 5. Un contrôle à la fois ; le journal reçoit toute la sortie
sh tools/bench/bench.sh cargo <conteneur> <label> <journal>.log 900 fmt --all -- --check
sh tools/bench/bench.sh run <conteneur> <label> <journal>.log 3600 env RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --workspace --no-deps --locked --offline

# 6. Les contrôles d’un domaine : renderer, rust ou all
UNLEASH_BENCH_LOGS=<dossier-des-journaux> sh tools/bench/gates.sh <conteneur> <label> renderer

# 7. Fin d’usage, sans force : arrêter et retirer le conteneur, puis son volume cargo-home.
#    Le volume de compilation se retire seulement s’il n’est pas partagé.
docker stop <conteneur>
docker rm <conteneur>
docker volume rm unleash-bench-<conteneur>-cargo-home
```

Pour les bancs dédiés, le nom complet des volumes s’obtient par `docker volume ls --filter name=<conteneur>`. La création par le nom physique du banc commun rattache par défaut les deux volumes indiqués ci-dessus. Pour employer le tmpfs d’un conteneur existant, utiliser son nom explicite avec `UNLEASH_BENCH_STORAGE=tmpfs`.

Un banc nommé qui monte le volume commun reçoit le profil de campagne du sélecteur `shared` (`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_PROFILE_DEV_DEBUG=0`) : sans lui, une campagne y compile une seconde famille d’artefacts, plus de 100 Go, et sature le disque de la machine virtuelle. Tout contrôle est en outre refusé quand le volume de compilation a moins de `UNLEASH_BENCH_MIN_FREE_KIB` de libres. Voir [RETEX-012](../../.claude/dev/retours-experience.md#retex-012--un-banc-nommé-sur-le-volume-de-compilation-commun-compile-une-seconde-famille-dartefacts).

| Sous-commande de `bench.sh` | Effet |
| --- | --- |
| `preflight <conteneur>` | Vérifie l’API, l’état `running` et le réseau `none`, l’inactivité, les versions, une écriture dans `/work`, `/tmp`, `/cargo-target` et `/cargo-home`, le lien du registre, la présence de GTK 3 et de WebKitGTK. |
| `create <conteneur> [--cpus N] [--memory T]` | Conteneur détaché, sans réseau, avec init Docker ; 4 CPU et 20g par défaut, 4096 processus au plus ; registre de l’hôte en lecture seule, volume `unleash-bench-<conteneur>-cargo-home`, volume de compilation sur `/cargo-target`. |
| `source <conteneur> <label> <révision>` | Extrait les chemins suivis de la révision dans `/work/src-<label>`, par `git archive` puis `tar -m` ; refuse une source déjà présente. |
| `source-package <conteneur> <label> <archive> <révision> <sha256>` | Vérifie le paquet tar gzip avant et après le transfert. Extrait son contenu sous `/work/src-<label>` après avoir retiré le niveau de tête. Refuse une source déjà présente. |
| `resync <conteneur> <label> <révision>` | Remplace l’arbre d’une source existante et garde `node_modules` et `dist`. |
| `run <conteneur> <label> <journal> <délai-s> <commande…>` | Lance une commande invitée dans `/work/src-<label>`, bornée par le délai. |
| `cargo <conteneur> <label> <journal> <délai-s> <arguments…>` | `run` pour `cargo +1.94.1 <arguments…>`. |
| `renderer <conteneur> <label> <journal> <délai-s> <arguments…>` | `run` pour `pnpm <arguments…>`, dans `apps/gui-renderer`. |
| `shell <conteneur> <commande…>` | Commande libre dans `/work`, bornée à 900 s : inspecter, recopier un fichier. |

Pour `source` et `resync`, committer dans le worktree avant de transférer. Un label de source contient au moins un caractère parmi `A-Z`, `a-z`, `0-9`, le point, le tiret et le soulignement. Les chemins transférés depuis Git comprennent `Cargo.toml`, `Cargo.lock`, les fichiers de configuration Rust, `crates`, `apps` et `.claude` hors `state`.

Le transfert inscrit le commit dans la source. Les journaux de contrôle commencent par cette révision, y compris pour le renderer. Si une source héritée ne porte aucune révision, reprendre son transfert avec `resync` avant de lancer un contrôle.

Pour vérifier le paquet de distribution, prendre sa révision et son empreinte dans le reçu d’assemblage. Donner une archive à racine unique et une étiquette de source neuve à `source-package`. Le banc inclut le SHA-256 du paquet dans les journaux du renderer et de Cargo.

Au premier transfert, installer puis construire le renderer de l’étiquette. Le crate de la GUI exige `apps/gui-renderer/dist`. Après un `resync`, réutiliser le résultat d’un build réussi de cette étiquette si le profil du renderer et les fichiers d’`apps/gui-renderer` sont identiques à ceux de son SHA de build. Vérifier ce dernier point avec `git diff --exit-code <sha-renderer> <sha-candidat> -- apps/gui-renderer`. Reconstruire si ces entrées ont changé ou si `dist/index.html` manque. L’installation peut reprendre `node_modules` et le magasin pnpm existants.

Pour qualifier l’attribution des modules du paquet source, utiliser cette commande à la place de `run build` après l’installation. Choisir le commit de l’outil dans le worktree du banc et renseigner `UNLEASH_BENCH_SOURCE_LABEL` avec l’étiquette du paquet transféré.

```sh
inventory=$(git show HEAD:tools/bench/renderer-module-inventory.mjs) || exit 1
sh tools/bench/bench.sh renderer "$container" "${label}-renderer" "$log" 1800 \
    exec node --input-type=module --eval "$inventory"
```

Le journal de code 0 doit contenir une ligne `__UNLEASH_RENDERER_MODULES__` et le marqueur terminal du banc. Le relevé JSON indique le SHA-256 des octets écrits de chaque chunk et le `renderedLength` fourni par Rollup pour chaque module. Cette longueur décrit le rendu du module avant les transformations finales du chunk. Une valeur nulle distingue une entrée sans code rendu d’un module absent du relevé.

Avant une campagne de tests qui touche aux scénarios terminal réels, construire le binaire de l’hôte des processus :

```sh
sh tools/bench/bench.sh run <conteneur> <label> <journal>.log 5400 cargo +1.94.1 build --workspace --all-features --locked --offline --bin unleash-process-host
```

### Tests à binaires de fixture

Certains tests sont `#[ignore]` parce qu’ils attendent un binaire que ni le banc ni la CI ne construisaient : ils ne tournaient nulle part. Les portées `rust` et `all` de `gates.sh` les exécutent désormais après `doc`, et la [CI](../../.github/workflows/ci.yml) fait de même sur `ubuntu-latest` et `macos-latest`. La portée `fixture` ne lance que cette étape ; elle suppose le renderer installé et construit.

1. `fixture-build` : `cargo build --workspace --all-features --locked --offline` des binaires `unleash`, `unleash-process-host` et `unleash-agent-worker`, dans `/cargo-target/debug`. Ils sont construits depuis la source transférée juste avant : sur le volume partagé, un binaire déjà présent peut venir d’un autre arbre (RETEX-010).
2. `fixture-test` : `cargo test --workspace --all-features --locked --offline --no-fail-fast -- --ignored`, avec `UNLEASH_TEST_AGENT_WORKER_BIN`, `UNLEASH_TEST_PROCESS_HOST_BIN`, `UNLEASH_F012_CLI_BIN` et `UNLEASH_TEST_CLI_BIN` posés sur ces chemins et `UNLEASH_LIVE_TESTS` retiré.

Une construction en échec laisse la passe non exécutée : un binaire resté sur le volume peut venir d’un autre arbre, le tester ne prouve rien. La passe doit exécuter au moins un test : une sortie à 0 sans aucun test exécuté est refusée (`aucun-test`), pour qu’un `--skip` trop large ou un test renommé ne rende pas un vert vide.

Tout `#[ignore]` n’est pas un test. La passe `fixture-test` en écarte deux sortes par `--skip` (liste et raisons dans `gates.sh`, identique dans `ci.yml`) :

- les quinze entrées de fixture fille, fonctions lancées seulement par leur parent avec un argv exact et un environnement propriétaire ; seules, elles paniquent ou tournent à vide. Une entrée nouvelle s’inscrit dans les deux listes : absente, elle serait lancée seule, et le gate ne rougit que si elle échoue ;
- les tests payants, par le préfixe `live_` de leur nom (règle de test ; aucun autre test ne le porte). Aucun n’existe à ce jour, et la garde `unleash_testkit::LiveTestGuard` refuse déjà sans `UNLEASH_LIVE_TESTS=1`.

Les tests payants ne tournent jamais dans les gates ni en CI.

Sous Linux, les tests propres à macOS ne sont pas compilés et restent ignorés : module `provider_service_evaluation::tests` du démon (quatre tests, deux entrées de fixture fille) et fixtures TCP d’`unleash-platform` (deux entrées). Ils tournent sur le runner macOS de la CI.

```sh
UNLEASH_BENCH_LOGS=<dossier-des-journaux> sh tools/bench/gates.sh <conteneur> <label> fixture
```

## Variables

| Variable | Effet | Valeur par défaut |
| --- | --- | --- |
| `UNLEASH_BENCH_IMAGE` | Image construite par `build.sh` et lancée par `create`. | `unleash-bench:1.94.1-bookworm-20261124` |
| `UNLEASH_BENCH_LABEL` | Valeur de l’étiquette Docker `io.unleash.bench` de l’image et du conteneur. | `tools/bench` |
| `UNLEASH_BENCH_LOCK_REVISIONS` | Révisions Git, une ou deux, des verrous du renderer que `build.sh` sème dans le magasin pnpm. | `HEAD` |
| `UNLEASH_BENCH_TARGET_VOLUME` | Volume de compilation monté sur `/cargo-target`. Le sélecteur `shared` exige le volume commun. | Volume commun pour son conteneur, sinon `unleash-bench-<conteneur>-target` |
| `UNLEASH_BENCH_LOCK_DIR` | Dossier du [verrou global des bancs](#verrou-global-des-bancs). | `.claude/cache/bench` du checkout racine |
| `UNLEASH_BENCH_SOURCE_LABEL` | Source de `run`, `cargo` et `renderer` quand l’étape porte un autre nom que la source. | le nom de l’étape |
| `UNLEASH_BENCH_SOURCE_SHA` | SHA Git complet attendu par `run`, `cargo` et `renderer`, relu sous le verrou avant la commande. | obligatoire avec `shared` |
| `UNLEASH_BENCH_LOGS` | Dossier des journaux de `gates.sh`, un fichier `<label>-<contrôle>.log` par contrôle. | `.claude/cache/bench/logs` du dépôt |
| `UNLEASH_BENCH_LOG_DIR` | Dossier des journaux de `bench-qualify.sh`. | `.claude/evidence/bench/qualify` du checkout racine |
| `UNLEASH_BENCH_MIN_FREE_KIB` | Espace libre minimal du volume de compilation, en Kio, pour lancer un contrôle. | `20971520` (20 Gio) |
| `UNLEASH_BENCH_SHELL_LIMIT` | Délai de `shell`. | `900s` |
| `UNLEASH_BENCH_BUILD_LIMIT` | Délai de `build.sh`. | `3600s` |
| `UNLEASH_BENCH_IN_MEMORY` | Chemin du script déjà lu en mémoire par sa garde. Ne pas le fixer. | aucun |

L’étiquette par défaut figure dans `build.sh` et dans `bench.sh`. Toute modification du `Dockerfile`, des verrous du renderer ou de la toolchain appelle une nouvelle étiquette : une étiquette identifie une recette, et la reconstruire effacerait la preuve de ce qu’elle contenait.

## Règles d’emploi

- Aucune commande `cargo`, `rustc`, `rustfmt`, `rustdoc`, `node` ni `pnpm` ne s’exécute sur l’hôte : tout passe par le banc.
- Un seul contrôle à la fois par conteneur, et un seul à la fois sur la machine pour les bancs qui partagent un volume de compilation (voir [verrou global des bancs](#verrou-global-des-bancs)). Un contrôle, un journal, un délai. Lire le journal entier avant de conclure.
- Un seul préchauffage à la fois par machine : transfert de sources, `pnpm install` et compilation écrivent beaucoup, et le disque de la machine virtuelle Docker est lent, souvent sur un partage réseau. Les autres bancs continuent de servir des contrôles courts.
- Ne jamais modifier un script de banc pendant que des bancs l’exécutent ou démarrent (voir [lecture des scripts en mémoire](#lecture-des-scripts-en-mémoire)).
- Cargo s’exécute avec `--locked --offline`. `RUSTFLAGS=-D warnings` et `CI=1` sont fixés comme dans la CI ; `CARGO_TARGET_DIR=/cargo-target` et `CARGO_HOME=/cargo-home` vivent dans les volumes du conteneur, jamais sur le partage SMB.
- Le banc refuse un conteneur arrêté, au réseau inattendu ou occupé, et signale une « issue inconnue » quand le processus invité n’a pas fini normalement. Attendre, réconcilier les effets déjà engagés, ne pas forcer.
- Docker est partagé avec d’autres piles. Ne toucher qu’aux conteneurs et volumes créés pour son propre usage, et les retirer sans force en fin d’usage. Un volume de compilation partagé ne se retire pas avec le banc qui l’a monté.
- Un test qui lance le vrai `unleashd` le possède par `unleash_testkit::OwnedChild` : un démon oublié par un test en échec occupe le banc et fait refuser tout contrôle suivant. Après un contrôle qui lance le démon, `docker top <conteneur> -eo pid,ppid,etime,args` ne doit montrer que docker-init et `sleep` ; un orphelin se réconcilie par `sh tools/bench/reconcile-orphan.sh`. Voir [RETEX-013](../../.claude/dev/retours-experience.md#retex-013--un-test-qui-lance-un-processus-le-possède-jusquà-sa-fin).
- Avant une longue série, exécuter chaque chemin du banc sur un cas réel et lire le résultat : `sh -n` et ShellCheck ne qualifient pas un script. Voir [RETEX-009](../../.claude/dev/retours-experience.md#retex-009--qualifier-un-script-de-banc-par-sa-première-exécution-réelle).

## Relevé de l’avancement R7

Pour préparer un point V1, calculer les preuves acceptées et les mentions de tests à partir des refs Git pertinentes.

```sh
mkdir -p .claude/evidence/g0000-v1/gap-map
python3 -B tools/design-package/trace_report.py . dev goal/g0003-m2 \
    --json .claude/evidence/g0000-v1/gap-map/trace.json
```

La première ref fournit le catalogue des exigences et les reçus `EV` acceptés. L’outil compte les identifiants de test distincts sur chaque ref et sur leur union, commentaires inclus. Le JSON conserve les SHA complets.

## Lecture des scripts en mémoire

Le shell lit un script commande par commande, depuis son fichier. Un script modifié en place pendant qu’un banc l’exécute peut donc rendre une erreur de syntaxe, ou exécuter un contenu altéré. Chaque script de `tools/bench/` se relit une fois en mémoire à son lancement, puis exécute cette copie : une modification ne touche que les invocations futures, y compris celles qu’un script en lance à un autre (`gates.sh` vers `bench.sh`).

**Non couvert** : une réécriture du fichier qui chevauche l’instant du lancement. Le script lu alors peut être vide ou tronqué, et le shell rend `0` sans rien exécuter. La garde ne protège que les instances déjà lancées ; elle ne dispense pas d’attendre la fin des bancs pour modifier un script.

## Verrou global des bancs

Les bancs qui partagent un volume de compilation y déversent des binaires à chemin unique (`target/debug/unleashd`, `unleash-process-host`) : deux bancs aux arbres différents pouvaient se les écraser entre la compilation et l’exécution. Chaque contrôle de `run`, `cargo` et `renderer` prend donc un verrou global, du début de la compilation à la fin de l’exécution.

Avec cette version de `bench.sh`, `source`, `source-package` et `resync` prennent aussi ce verrou sur le conteneur commun, qu’on l’appelle `shared` ou par son nom physique. Pour un script plus ancien ou un accès direct à Docker, ROOT enchaîne le transfert et le contrôle avant de laisser la place au consommateur suivant.

Le verrou est un dossier `hold`, créé par `mkdir` sous `$UNLEASH_BENCH_LOCK_DIR`, qui contient l’identifiant de son propriétaire. Un contrôle qui attend affiche « Attente du verrou des bancs » et abandonne au bout de quatre heures (code `3`). Le propriétaire libère le verrou à la sortie. Si son processus a disparu, ROOT vérifie les appels Docker et l’absence de contrôle actif avant de retirer le verrou abandonné. Les agents relancent ensuite leur commande sur le même SHA.

Par défaut, le dossier du verrou est `.claude/cache/bench` du checkout racine du dépôt : il est commun à tous ses worktrees, donc à tous les bancs qui en sont issus. Deux clônes du dépôt ont deux verrous distincts ; leur donner le même `UNLEASH_BENCH_LOCK_DIR`.

### Marque d’arbre

Les artefacts des crates du dépôt portent le même nom d’un arbre à l’autre, et leur fraîcheur repose sur les dates : après qu’un autre arbre a compilé, Cargo les croit à jour et lie le code de l’autre. À chaque contrôle d’une commande autre que `pnpm`, le verrou pris, le banc lit la marque `/cargo-target/.unleash-last-tree` du volume de compilation. Si elle désigne un autre répertoire de source, il rend plus récentes toutes les sources du dépôt (`crates`, `Cargo.toml`, `Cargo.lock`) et écrit le sien. Cargo recompile ainsi les crates du dépôt. Les dépendances ayant la même version, le même registre et un profil de compilation compatible restent réutilisables. Un contrôle du renderer par `pnpm` laisse cette marque intacte. Si la racine de source du banc n’existe pas encore, la commande invitée produit son propre message.

Sur un volume partagé entre arbres différents, les deux mécanismes sont nécessaires ensemble : le verrou empêche l’écrasement pendant un contrôle, la marque d’arbre empêche la réutilisation entre deux contrôles. Sans volume partagé, aucun des deux n’est nécessaire, mais chaque banc compile ses dépendances à froid.

Lors d’un changement d’arbre, vérifier que le journal montre `Compiling unleash-<crate>` pour les crates concernés. Pour un second contrôle sur le même arbre, la réutilisation des artefacts du même SHA est attendue. Voir [RETEX-010](../../.claude/dev/retours-experience.md#retex-010--ne-pas-partager-un-volume-de-compilation-entre-arbres-différents-sans-verrou-ni-marque-darbre).

## Codes de sortie de `bench.sh`

| Code | Sens |
| --- | --- |
| `0` | Le contrôle a réussi. |
| `1` | Le contrôle a échoué (`fmt --check`, Clippy, un test, un lint). `docker` rend aussi `1` pour un conteneur absent : lire le message. |
| `101` | Erreur cargo. |
| `2` | Usage. |
| `3` | Banc refusé : API muette, conteneur arrêté ou réseau inattendu, banc occupé, source déjà présente ou absente, verrou des bancs occupé depuis plus de quatre heures. Issue inconnue : délai dépassé, marqueur absent, code invité autre que `0`, `1` et `101`. |
| `124` ou `137` | Un appel Docker au banc a dépassé son délai. Le script s’arrête sans message et ses effets sont à réconcilier. |
| autre | Une commande hôte a échoué, par exemple `128` pour une révision inconnue. |

Un contrôle terminé se termine par le marqueur `__UNLEASH_BENCH_TERMINAL__ <étape> <code>` dans son journal, écrit seulement quand le processus invité s’est arrêté lui-même avec un code connu. Un échec de contrôle (`1`, `101`) est un résultat ; une issue inconnue n’en est pas un.

Après une interruption, vérifier l’inactivité du banc (`docker top <conteneur> -eo pid,comm`), puis l’état de `/work/src-<label>` : un répertoire vide laissé par un transfert interrompu se retire par `shell <conteneur> "rmdir /work/src-<label>"`, un arbre complet se remplace par `resync`.

`gates.sh` sort à `0` si tous les contrôles demandés sont verts, à `1` sinon : contrôle en échec ou non exécuté. Les contrôles renderer qui suivent une installation en échec ne sont pas exécutés, car un `resync` conserve `node_modules` et un test vert aurait pu tourner sous l’ancienne version ; la passe de [tests à binaires de fixture](#tests-à-binaires-de-fixture) qui suit une construction en échec ne l’est pas plus. Le résultat de chaque contrôle est dans le résumé final et dans les journaux.

## Ce que prouve le banc

Sur la révision citée par le transfert (`source` imprime le commit), dans un conteneur Linux sans réseau, sur la plateforme de l’hôte Docker (arm64 sur Apple Silicon), une commande terminée par son marqueur s’est exécutée avec le code annoncé. Le journal conserve toute sa sortie. `gates.sh` lance les mêmes commandes que la CI, aux options près qu’impose l’absence de réseau (`--locked --offline`, magasin pnpm préchargé).

## Ce que le banc ne prouve pas

- Les validations propres à Darwin : elles exigent le [runner macOS dédié](../../.claude/rules/rust.md#exécution-locale-dans-docker). Les huit `#[ignore]` compilés seulement sur macOS (voir [tests à binaires de fixture](#tests-à-binaires-de-fixture)) restent hors de portée du banc.
- Le passage de la CI distante, qui reste à observer sur `ubuntu-latest` et `macos-latest`. Le banc ne remplace ni ne devance ce résultat.
- `cargo deny check`, que `gates.sh` ne lance pas.
- L’absence de dérive ts-rs : le banc extrait une archive sans répertoire `.git` et ne peut pas reproduire le `git diff --exit-code` de la CI.
- Les tests live, qui exigent un réseau que le conteneur n’a pas ; les gates ne les sélectionnent jamais.

## Limites

- Qualifié sur Docker Desktop pour Mac seulement (conteneur Linux arm64 sur Apple Silicon). Autre moteur, autre contexte ou autre socket : adapter `bench.sh`, `build.sh` et refaire la qualification.
- Le disque de la machine virtuelle est lent : les appels Docker du banc sont bornés entre 90 s et 30 min, et un contrôle dispose de son délai plus 600 s. Une expiration reste une issue inconnue, à réconcilier avant de reprendre.
- `--cpus` est un quota, pas un jeu de processeurs : `nproc` voit ceux de la machine virtuelle. Un banc à un processeur n’a pas la capacité d’un poste ; un test sensible au temps peut y expirer.
- Un contrôle dont la commande sort avec un autre code que `0`, `1` et `101` est rapporté comme issue inconnue (`3`), pas comme un échec de contrôle : c’est le cas de `tsc` sur une erreur de type (code `2`). Le journal dit lequel.
- `create` lance l’image sans vérifier qu’elle existe : une étiquette absente provoque une tentative de tirage, donc un accès réseau.
- Le registre Cargo de l’hôte n’est pas vérifié contre `Cargo.lock` : une crate absente se traduit par une erreur cargo hors ligne.
- La version de la toolchain figure dans `rust-toolchain.toml`, dans le `Dockerfile` et dans la variable `toolchain` de `bench.sh` et de `gates.sh`. Une montée de version les change ensemble et reconstruit l’image.
