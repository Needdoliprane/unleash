# Déploiement & Exploitation (Local, Docker Compose, MySQL, SSE/NATS, Kubernetes)

Ce guide compare les modes de déploiement disponibles dans le [`Makefile`](../Makefile) et explicite les frontières techniques réelles de la V1.

## 1. Tableau comparatif

| Mode | Cible `make` | Persistance | Exposition réseau | Usage recommandé |
| --- | --- | --- | --- | --- |
| **Local natif** | `make up` / `make quickstart` | SQLite WAL dans `$(DATA_ROOT)` | `127.0.0.1:7432` (Web) + UDS `0600` | Poste développeur, 5 min |
| **Docker Compose local** | `make up-web-docker` | Volume Docker `unleash_local_data` | `127.0.0.1:17433` (`unleashd` `network_mode: none`) | Isolation conteneur sans Keycloak |
| **Docker Compose OIDC** | `make up-oidc` | Volume dédié + réseau `ovtp-identity` | `https://unleash.ovpt.localhost:17432` | Recette SSO Keycloak multi-comptes |
| **Kubernetes DEV / QA** | `make k8s-dry-run` / `make up-k8s-dev` | XFS local WAL + sync NFS (`PVC`) | Ingress TLS (`cert-manager` + Keycloak) | Environnement partagé DEV/QA |

### Jobs éphémères AI-Guard

Avec `AIGUARD_EXECUTION_MODE` défini, `auto-entrypoint` refuse de terminer sur l’aide (code 2). Une image de mission doit fournir une commande explicite `unleash worker run` ou `unleash worker resume`, la configuration `--aifm-config` et les entrées de l’étape attendue. La présence des seuls identifiants de mission ne déclenche aucun travail. Le mode UI persistant s’utilise sans `AIGUARD_EXECUTION_MODE`.

## 2. Frontière MySQL (`ADR-21`) en V1

En V1, **SQLite WAL est l'unique moteur runtime sélectionnable** d'`unleashd` (writer unique dédié, sauvegarde à chaud via `RequestBackup`).
Conformément à `ADR-21`, `StorageBackend::MySql` n'est **pas** un backend de production sélectionnable en CLI/daemon normal : la barrière de démarrage échoue volontairement fail-closed (`StorageBackendUnavailable`), tandis que le harnais MySQL reste réservé aux tests qualifiés. Pour vérifier cette barrière sur votre poste :

```sh
make up-mysql
```

Cela affiche la frontière V1 et exécute le test de barrière réel `t_f001_006_startup_barrier`.

## 3. Flux temps réel SSE & architecture NATS (`ADR-26`)

Par invariant (`INV-032` / `ADR-24` / `ADR-26`), **aucune dépendance NATS ou PostgreSQL** n'existe dans les crates Unleash : Unleash n'embarque pas de mode serveur NATS autonome.
- **NATS JetStream + PostgreSQL** vivent **au-dessus** d'Unleash dans le coordinateur externe `AIFM C12` pour le partitionnement multi-entreprises (`per_event` / `micro_batch` : 1 workflow = 1 entreprise, DLQ et circuit-breaker).
- **Unleash** expose nativement :
  - le flux HTTP **SSE `/api/v1/events`** (reprise `Last-Event-ID` ou `ResyncRequired`) ;
  - la passerelle CLI opt-in `worker-missions.v2` (`unleash worker run --shard-id ...`, `crates/unleash-aifm-bootstrap`).

Vérifier les deux avec :
```sh
make up-nats
```

## 4. Docker Compose autonome vs `ovtp-ops`

- [`deploy/web/compose.local.yaml`](../deploy/web/compose.local.yaml) démarre une pile isolée sous le nom de projet Compose `unleash-local` et le port `DOCKER_WEB_PORT=17433` pour ne jamais entrer en collision avec `unleash-ovtp-ops` (`:17432`).
- `make down-all` vérifie l'arrêt réel d'`unleashd` et de la pile `unleash-local` avant suppression des fichiers de rendez-vous et propage toute erreur d'arrêt.
- `make reset CONFIRM=1` purge **exclusivement** `$(DATA_ROOT)` (uniquement si un marqueur d'appartenance `dev-seed/seed.json`, `unleash-authority.db` ou `.unleash-make-root` est présent) et les conteneurs/volumes `unleash-local`, avec blocage strict empêchant toute atteinte à un répertoire non marqué, `/`, `$HOME`, au dépôt ou à `ovtp_ops_pg_data`.

## 5. Kubernetes DEV / QA & Haute Disponibilité (`HA-Warm-Recovery` / `HA-Active`)

Les overlays [`deploy/k8s/overlays/dev`](../deploy/k8s/overlays/dev/kustomization.yaml) et [`deploy/k8s/overlays/qa`](../deploy/k8s/overlays/qa/kustomization.yaml) appliquent `PodSecurityStandard: restricted`, digests immuables et hydre/sync SQLite WAL (`HA-Warm-Recovery`). Le profil prêt pour la production HA (`unleash-web` `replicas: 2` avec sessions signées HMAC-SHA256 + `unleash-daemon` actif-passif sur `Lease` K8s `15s/10s/2s`) est défini dans [`deploy/k8s/overlays/prod-ha`](../deploy/k8s/overlays/prod-ha/kustomization.yaml) et documenté dans [`docs/deployment-ha.md`](deployment-ha.md). Voir [`deploy/k8s/README.md`](../deploy/k8s/README.md) et utilisez `make k8s-dry-run` avant `make up-k8s-dev`.

La matrice exige des tests Cargo effectivement réussis pour les conditions 7, 8 et 10. La condition 7 exige au moins quatre réussites, dont le refus explicite du backend MySQL, zéro échec, zéro test ignoré et un inventaire MySQL non vide. Elle ne qualifie pas un serveur MySQL.

Lors d’une sauvegarde ou restauration gérée, chaque objet est lu par blocs de 8 Kio. Sa taille et son SHA-256 sont vérifiés avant le renommage du fichier de destination.

Pour un même flux SQLite, la publication de `current` compare le couple (époque, séquence) sous verrou de volume. L’ancien instantané reste courant en cas de régression ou de changement de lignée. Si sa base ou son marqueur est corrompu, la comparaison reprend sur la génération intègre de repli.

La condition C5 exige le bilan final `23/23 PASS` du pack local, un code de sortie nul et aucune erreur signalée. Le pack compte les contrôles terminés. Une ligne isolée `OK` ou `[PASS]` ne valide plus la campagne.

Pour vérifier le calcul des verdicts sans déployer, lancez `python3 -B -m unittest discover -v -s tools -p "test_deployments_matrix*.py"`. Ces tests utilisent des doubles locaux et incluent la lecture du bilan produit par le pack.
