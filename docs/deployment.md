# Déploiement & Exploitation (Local, Docker Compose, MySQL, SSE/NATS, Kubernetes)

Ce guide compare les modes de déploiement disponibles dans le [`Makefile`](../Makefile) et explicite les frontières techniques réelles de la V1.

## 1. Tableau comparatif

| Mode | Cible `make` | Persistance | Exposition réseau | Usage recommandé |
| --- | --- | --- | --- | --- |
| **Local natif** | `make up` / `make quickstart` | SQLite WAL dans `$(DATA_ROOT)` | `127.0.0.1:7432` (Web, jeton de lancement `0600`) + UDS `0600` | Poste développeur, 5 min |
| **Docker Compose local** | `make up-web-docker` | Volume Docker `unleash_local_data` | `127.0.0.1:17433` (`unleashd` `network_mode: none`) | Isolation conteneur sans Keycloak |
| **Docker Compose OIDC** | `make up-oidc` | Volume dédié + réseau `ovtp-identity` | `https://unleash.ovpt.localhost:17432` | Recette SSO Keycloak multi-comptes |
| **Kubernetes DEV / QA** | `make k8s-dry-run` / `make up-k8s-dev` | XFS local WAL + sync NFS (`PVC`) | Ingress TLS (`cert-manager` + Keycloak) | Environnement partagé DEV/QA |
| **Kubernetes Airgap B2B (Stack 2)** | `kubectl apply -k deploy/k8s/overlays/homelab-{dev,qa}-airgap` | XFS local WAL + sync NFS dédié (`unleash-airgap`) | Ingress TLS + mTLS `ovtp-local-llm` (`0` egress Internet) | Stack isolée adossée à `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` |

### Jobs éphémères AI-Guard

Avec `AIGUARD_EXECUTION_MODE` défini, `auto-entrypoint` refuse toujours de démarrer une mission (code `2`). Pour un Pod `worker-v2*` lancé par AI-Guard (`OPUS-027`, `ADR-25`), utiliser explicitement `unleash worker mission` (`args: ["worker", "mission"]`) avec le contrat complet des 15 variables `AIGUARD_*` (`AIGUARD_EXECUTION_MODE` ∈ `initial|resume`, `AIGUARD_MISSION_ID`, `AIGUARD_ATTEMPT_ID`, `AIGUARD_TENANT_ID`, `AIGUARD_INSTALLATION_ID`, `AIGUARD_C12_BASE_URL`, `AIGUARD_WORKER_EGRESS_MODE`, `AIGUARD_ACTIVE_DEADLINE_SECONDS`, `AIGUARD_WORKER_MTLS_{CA,CERT,KEY}_PATH`, `AIGUARD_BEARER_TOKEN_PATH`, `AIGUARD_POLICY_DIGEST`, `AIGUARD_IMAGE_DIGEST`, `AIGUARD_POD_UID`, plus `AIGUARD_CHECKPOINT_SHA256` en `resume`). La commande valide tout le contrat en mémoire avant de créer l'état sous `/workspace/.unleash-mission` (refus code `2` si une variable manque ou est invalide), supervise un `unleashd` éphémère sur UDS privé `0700`, puis exécute le pipeline `initial` ou `resume`. Le mode UI persistant s’utilise sans `AIGUARD_EXECUTION_MODE`.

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

Les overlays [`deploy/k8s/overlays/dev`](../deploy/k8s/overlays/dev/kustomization.yaml) et [`deploy/k8s/overlays/qa`](../deploy/k8s/overlays/qa/kustomization.yaml) ciblent l'image durcie **distroless `gcr.io/distroless/cc-debian13:nonroot`** (builders Trixie `glibc 2.41`, `0C/0H` fixable, zéro shell, initialisations et sondes Rust natives `unleash runtime`, `preStop.sleep` natif K8s), appliquent `PodSecurityStandard: restricted`, la politique VAP `ovpt-pod-runtime-hardening` (`0` warning), les `CiliumNetworkPolicy` L7 `toFQDNs` (`unleash-cloud-egress-cnp`, zéro `0.0.0.0/0`, zéro `podSelector: {}`), les digests immuables et hydre/sync SQLite WAL (`HA-Warm-Recovery`, exception `runc` documentée avec overlay opt-in [`dev-gvisor`](../deploy/k8s/overlays/dev-gvisor/kustomization.yaml) pour qualification `runsc`). Les overlays isolés Stack 2 « Airgap B2B » [`homelab-dev-airgap`](../deploy/k8s/overlays/homelab-dev-airgap/kustomization.yaml) et [`homelab-qa-airgap`](../deploy/k8s/overlays/homelab-qa-airgap/kustomization.yaml) déploient une instance distincte dans `namespace: unleash-airgap` sans egress Internet ni partage de persistance avec `namespace: unleash`. **Production HA non qualifiée.** L’[overlay prod-ha](../deploy/k8s/overlays/prod-ha/kustomization.yaml) active `runtimeClassName: gvisor`, `CiliumNetworkPolicy/unleash-web-ha-egress-cnp` et la conformité complète VAP `ovpt-pod-runtime-hardening`, mais n’est pas exploitable en actif-passif tant que le daemon refuse le mode `active_lease`. Voir les [prérequis et limites](deployment-ha.md). Voir [`deploy/k8s/README.md`](../deploy/k8s/README.md) et utilisez `make k8s-dry-run` avant `make up-k8s-dev`.

**Gestion des secrets OpenBao + ESO (`deploy/k8s/eso/`)** : les bundles déclaratifs Phase 1 ([`staging`](../deploy/k8s/eso/staging/dev/cloud/kustomization.yaml)) synchronisent les miroirs `*-eso-staging` (`SecretStore/openbao-unleash`, namespace-scoped, TLS strict via `ConfigMap/ovtp-identity-config`, zéro `ClusterRole`/`ClusterSecretStore`) sans altérer les overlays existants. Les bundles Phase 2 prêts-à-appliquer ([`cutover`](../deploy/k8s/eso/cutover/dev/cloud/kustomization.yaml)) adoptent les secrets finaux (`creationPolicy: Merge`, `deletionPolicy: Retain`) et montent directement les Secrets en lecture seule (`defaultMode: 288`, compatible bascule atomique `..data`) pour le rechargement à chaud (`OIDC_CLIENT_SECRET_FILE` dans `unleash-web`, `unleash-dam-bridge` et Airgap `ovtp-local-llm-client-tls` dans `unleashd`), tout en appliquant strictement l'invariant Airgap `ARB-2` (`externalsecret-llm-providers.yaml` opt-in Cloud uniquement, absent en Airgap) et en documentant l'option OpenBao Transit KMS (`<env>-unleash-kek`). Vérification offline : `python3 -B -m unittest discover -v -s tools -p "test_eso_manifests.py"`.

La matrice exige des tests Cargo effectivement réussis pour les conditions 7, 8 et 10. La condition 7 exige au moins quatre réussites, dont le refus explicite du backend MySQL, zéro échec, zéro test ignoré et un inventaire MySQL non vide. Elle ne qualifie pas un serveur MySQL.

Lors d’une sauvegarde ou restauration gérée, chaque objet est lu par blocs de 8 Kio. Sa taille et son SHA-256 sont vérifiés avant le renommage du fichier de destination.

Pour un même flux SQLite, la publication de `current` compare le couple (époque, séquence) sous verrou de volume. L’ancien instantané reste courant en cas de régression ou de changement de lignée. Si sa base ou son marqueur est corrompu, la comparaison reprend sur la génération intègre de repli.

La condition C5 exige le bilan final `23/23 PASS` du pack local, un code de sortie nul et aucune erreur signalée. Le pack compte les contrôles terminés. Une ligne isolée `OK` ou `[PASS]` ne valide plus la campagne.

Pour vérifier le calcul des verdicts sans déployer, lancez `python3 -B -m unittest discover -v -s tools -p "test_deployments_matrix*.py"`. Ces tests utilisent des doubles locaux et incluent la lecture du bilan produit par le pack.
