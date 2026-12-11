# Déploiement & Exploitation (Local, Docker Compose, MySQL, SSE/NATS, Kubernetes)

Ce guide compare les modes de déploiement disponibles dans le [`Makefile`](../Makefile) et explicite les frontières techniques réelles de la V1.

## 1. Tableau comparatif

| Mode | Cible `make` | Persistance | Exposition réseau | Usage recommandé |
| --- | --- | --- | --- | --- |
| **Local natif** | `make up` / `make quickstart` | SQLite WAL dans `$(DATA_ROOT)` | `127.0.0.1:7432` (Web) + UDS `0600` | Poste développeur, 5 min |
| **Docker Compose local** | `make up-web-docker` | Volume Docker `unleash_local_data` | `127.0.0.1:17433` (`unleashd` `network_mode: none`) | Isolation conteneur sans Keycloak |
| **Docker Compose OIDC** | `make up-oidc` | Volume dédié + réseau `ovtp-identity` | `https://unleash.ovpt.localhost:17432` | Recette SSO Keycloak multi-comptes |
| **Kubernetes DEV / QA** | `make k8s-dry-run` / `make up-k8s-dev` | XFS local WAL + sync NFS (`PVC`) | Ingress TLS (`cert-manager` + Keycloak) | Environnement partagé DEV/QA |

## 2. Frontière MySQL (`ADR-21`) en V1

En V1, **SQLite WAL est l'unique moteur runtime actif** d'`unleashd` (writer unique dédié, sauvegarde à chaud via `RequestBackup`).
Conformément à `ADR-21`, `StorageBackend::MySql` échoue volontairement à la barrière de démarrage (`StorageBackendUnavailable`, fail-closed) si aucun serveur MySQL qualifié n'est provisionné avec la feature dédiée. Pour vérifier cette barrière sur votre poste :

```sh
make up-mysql
```

Cela affiche la frontière V1 et exécute le test de barrière réel `t_f001_006_startup_barrier`.

## 3. Flux temps réel SSE & architecture NATS (`ADR-26`)

Par invariant (`INV-032` / `ADR-24` / `ADR-26`), **aucune dépendance NATS ou PostgreSQL** n'existe dans les crates Unleash.
- **NATS JetStream** vit **au-dessus** d'Unleash dans le coordinateur `AIFM C12` pour le partitionnement multi-entreprises (`per_event` / `micro_batch` : 1 workflow = 1 entreprise, DLQ et circuit-breaker).
- **Unleash** expose nativement :
  - le flux HTTP **SSE `/api/v1/events`** (reprise `Last-Event-ID` ou `ResyncRequired`) ;
  - la passerelle CLI opt-in `worker-missions.v2` (`crates/unleash-aifm-bootstrap`).

Vérifier les deux avec :
```sh
make up-nats
```

## 4. Docker Compose autonome vs `ovtp-ops`

- [`deploy/web/compose.local.yaml`](../deploy/web/compose.local.yaml) démarre une pile isolée sous le nom de projet Compose `unleash-local` et le port `DOCKER_WEB_PORT=17433` pour ne jamais entrer en collision avec `unleash-ovtp-ops` (`:17432`).
- `make down-all` arrête proprement vos processus locaux et la pile `unleash-local` en préservant les volumes.
- `make reset CONFIRM=1` purge **exclusivement** `$(DATA_ROOT)` et les conteneurs/volumes `unleash-local`, avec blocage strict empêchant toute atteinte à `/`, `$HOME`, au dépôt ou à `ovtp_ops_pg_data`.

## 5. Kubernetes DEV / QA

Les overlays [`deploy/k8s/overlays/dev`](../deploy/k8s/overlays/dev/kustomization.yaml) et [`deploy/k8s/overlays/qa`](../deploy/k8s/overlays/qa/kustomization.yaml) appliquent `PodSecurityStandard: restricted`, digests immuables et hydre/sync SQLite WAL. Voir [`deploy/k8s/README.md`](../deploy/k8s/README.md) et utilisez `make k8s-dry-run` avant `make up-k8s-dev`.
