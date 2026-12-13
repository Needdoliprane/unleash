# Haute Disponibilité (HA) Kubernetes — OVPT Unleash

Ce guide décrit de manière explicite et vérifiable les **deux topologies Kubernetes** d'OVPT Unleash conformément au contrat plateforme `ovtp-ops/docs/ha-contract.md` :

1. **`HA-Warm-Recovery` (SQLite WAL + synchronisation atomique NFS — profil homelab DEV & QA par défaut)** ;
2. **`HA-Active` (façade `unleash-web` actif-actif `replicas: 2` + `unleash-daemon` actif-passif sur `Lease` K8s, backend MySQL ADR-21 + NATS ADR-26 — profil prêt pour la production HA)**.

---

## 1. Comparatif des deux topologies

| Critère | `HA-Warm-Recovery` (`overlays/dev`, `overlays/qa`) | `HA-Active` (`overlays/prod-ha`) |
| :--- | :--- | :--- |
| **Niveau HA OVPT** | Niveau 4 — Exemption explicite mono-écrivain (`EXEMPT` dans `verify-k8s-ha.py`) | Niveau 1 (`unleash-web`: `HA-Stateless`) + Niveau 2 (`unleash-daemon`: `HA-Coordinator`) |
| **Topologie Pods** | 1 Pod unique (`unleashd` + `unleash-web` via UDS `0600`, `replicas: 1`, `strategy: Recreate`) | `Deployment/unleash-web` (`replicas: 2`, `RollingUpdate maxUnavailable: 0`) + `Deployment/unleash-daemon` (`replicas: 2`, `Lease` K8s) |
| **Sessions Web OIDC** | Magasin opaque serveur en RAM (`SessionStore`, cookie `__Host-unleash_session`) | Cookies signés **HMAC-SHA256** (`session_signing_key_file`, `0400`, `>= 32` octets) partagés entre les réplicas `unleash-web` |
| **Anti-double exécution** | Verrou OS exclusif `AuthorityLock` + `strategy: Recreate` (`INV-032`) | Élection de leader `coordination.k8s.io/v1` `Lease` (`15s/10s/2s`) + clôture monotone `fence` (`crates/unleash-daemon/src/ha_leader.rs`) |
| **Stockage** | SQLite WAL sur `emptyDir` local + instantanés atomiques monotones NFS (`--persist-sync-interval-secs 3`) | Backend relationnel HA MySQL 8.4 TLS (`ADR-21`) + bus événementiel NATS JetStream HA (`ADR-26`) |
| **RPO mesuré** | **`0 s`** sur arrêt gracieux (`SIGTERM` + flush final) · **`<= 3 s`** sur `SIGKILL` / perte de nœud | **`0 s`** (transactions engagées en datastore HA) |
| **RTO mesuré** | **`< 30 s`** (observé `~8–15 s` avec sondes `startupProbe 1s` + `init-unleashd-dirs --hydrate-only`) | **`0 s`** HTTP/UI (`0` erreur 5xx sur perte d'1 Pod `unleash-web`) · **`< 15 s`** bascule scheduler/daemon |
| **Sécurité** | `PodSecurity restricted`, UID 1000, `readOnlyRootFilesystem: true`, 0 TCP sur `unleashd` (`INV-032`), 0 secret exposé (`INV-052`) | Idem + `Role` minimal scopé sur le seul `Lease` nommé `unleash-scheduler-leader` |

---

## 2. Profil `HA-Warm-Recovery` (homelab DEV & QA)

Défini dans [`deploy/k8s/base/deployment.yaml`](../deploy/k8s/base/deployment.yaml) et les overlays [`deploy/k8s/overlays/dev/`](../deploy/k8s/overlays/dev/kustomization.yaml) et [`deploy/k8s/overlays/qa/`](../deploy/k8s/overlays/qa/kustomization.yaml) :

- **Exemption explicite et traçable** : le `Deployment/unleash` porte les annotations normatives `ovpt.io/ha-tier: "HA-Warm-Recovery"`, `ovpt.io/ha-exemption-reason`, `ovpt.io/ha-rpo-graceful: "0s"`, `ovpt.io/ha-rpo-sigkill: "3s"` et `ovpt.io/ha-rto-target: "30s"`, ainsi que le label `app: unleash` attendu par `verify-k8s-ha.py --pod-kill --env qa --target unleash`.
- **Arrêt et publication finale**
  - `unleash-web` exécute `lifecycle.preStop` (`sleep 5`) pour laisser Traefik vider les requêtes HTTP en cours avant `SIGTERM` (`DRN=Y` dans l'audit HA).
  - Après `SIGTERM`, `unleashd` demande le drainage et tente la dernière synchronisation de SQLite vers `/var/lib/unleash-persist`. Un rapport absent, partiel ou inconnu, une interruption de la tâche périodique ou un échec de copie finale donnent une sortie en erreur. Une copie réussie conserve une erreur antérieure.
  - Avant de réutiliser le volume après un échec, vérifier `current`, le marqueur `COMPLETE.json` et la position du dernier événement engagé. La fenêtre de 60 secondes dépend du temps de drainage et des E/S. Mesurer la perte éventuelle sur le volume réel.
- **Reprise rapide (`RTO < 30 s`)** : `startupProbe` cadencée à `1 s` (`failureThreshold: 30`), `readinessProbe` à `5 s` et `livenessProbe` à `15 s` sur les deux conteneurs (`unleash status` IPC borné côté `unleashd` et `/api/v1/healthz` côté `unleash-web`).

### Qualification QA (`HA-Warm-Recovery`)

Après un redémarrage, comparez séparément l’époque et la séquence dans le même flux. Par exemple, la publication de (4, 19) après (3, 20) doit échouer avec `StaleFence` et laisser `current` intact.

En cas de perte du lien `current`, la publication et la restauration comparent les positions des générations vérifiées. Ne déduisez pas leur ordre du seul nom de répertoire. Une divergence de lignée ou deux positions incomparables nécessitent une réconciliation hors ligne.

Lancez `--hydrate-only` avant tout démarrage du daemon sur un disque local réservé à cette instance. Une seconde passe reprend les fichiers identiques et complète les absents. Si une base ou un objet diffère, ou si un fichier SQLite annexe subsiste, conservez le disque et rapprochez-le du dernier état publié avant de reprendre. L’installation atomique de chaque fichier nécessite les liens physiques sur le disque local.

```sh
source ~/homelab-k8s/env.sh
# 1. Audit déclaratif & live (0 GAP attendu sur unleash, PRB=Y, DRN=Y, EXEMPT HA-Warm-Recovery)
python3 -B ../ovtp-ops/scripts/verify-k8s-ha.py --audit-only --env qa

# 2. Test de panne réelle sous rafale HTTPS continue
python3 -B ../ovtp-ops/scripts/verify-k8s-ha.py --pod-kill --env qa --target unleash

# 3. Preuve E2E complète + survie projet après hard-kill sans régression (epoch, seq)
python3 -B tools/e2e/verify_k8s_unleash.py --env qa --compare-dev
```

---

## 3. Profil `HA-Active` (Production HA — `deploy/k8s/overlays/prod-ha/`)

L'overlay [`deploy/k8s/overlays/prod-ha/`](../deploy/k8s/overlays/prod-ha/kustomization.yaml) sépare la façade HTTP/UI et le plan de contrôle pour éliminer le SPOF sur perte d'un Pod ou d'un worker :

1. **Façade `Deployment/unleash-web` (`HA-Stateless`, actif-actif)** :
   - `replicas: 2`, `strategy: RollingUpdate (maxUnavailable: 0, maxSurge: 1)`, `topologySpreadConstraints` (`kubernetes.io/hostname`, `maxSkew: 1`), `PodDisruptionBudget` (`minAvailable: 1`), `lifecycle.preStop` (`sleep 5`), `terminationGracePeriodSeconds: 30`.
   - **Sessions OIDC entre réplicas**. Activer `session_signing_key_file` dans `[web]` (clé hexadécimale d’au moins 32 octets montée en `0400` dans un `emptyDir` RAM depuis un Secret K8s partagé). La signature HMAC-SHA256 permet la vérification du cookie sur un autre réplica. Celui-ci conserve les droits et la durée restante, dans la limite de sa propre politique. La dernière activité et les révocations restent en mémoire locale bornée. Le redémarrage ou le changement de réplica peut donc perdre leur trace.
   - La cible `cargo test --locked -p unleash-web --test ha_multi_pod` exerce des serveurs de test. Qualifier séparément la bascule sur de vrais Pods, la révocation globale après logout et l’expiration après inactivité.

2. **Plan de contrôle `Deployment/unleash-daemon` (`HA-Coordinator`, actif-passif)** :
   - `replicas: 2`, `topologySpreadConstraints` (`maxSkew: 1`), `PodDisruptionBudget` (`minAvailable: 1`), `terminationGracePeriodSeconds: 60`, adossé à MySQL 8.4 TLS (`ADR-21`) et NATS JetStream (`ADR-26`).
   - **Élection de leader `coordination.k8s.io/v1` `Lease`** (`15s` / `10s` / `2s`, `Role` RBAC minimal scopé sur `resourceNames: ["unleash-scheduler-leader"]`) : au plus 1 leader actif à tout instant, clôture monotone `fence = lease_transitions` refusant fail-closed (`LeaseError::StaleFence`) tout ancien leader ralenti, bascule `< 15 s` sur crash et bascule immédiate sur libération volontaire `SIGTERM`.
   - Preuve automatisée : `cargo test --locked -p unleash-daemon --test t_ha_leader_election` (**0 double exécution** sur 20 ticks, bascule `< 15 s`, rejet `StaleFence`, libération volontaire `SIGTERM`).

### Contrôle de rendu Kustomize (`prod-ha`)

```sh
kubectl kustomize deploy/k8s/overlays/prod-ha >/dev/null
```

Voir aussi :
- [Guide de déploiement général](deployment.md)
- [Guide opérateur Kubernetes DEV & QA](../deploy/k8s/README.md)
- [Interface Web & SSO OIDC](web-and-oidc.md)
