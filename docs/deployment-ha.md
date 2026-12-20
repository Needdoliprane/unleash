# Haute Disponibilité (HA) Kubernetes — OVPT Unleash

**Production HA non qualifiée.** DEV et QA utilisent une seule autorité
SQLite et des sauvegardes. Le profil `prod-ha` décrit une cible. Dans cette
version, `unleashd` refuse `UNLEASH_HA_MODE=active_lease` avant tout démarrage
d’autorité, car les Pods ne partagent ni bail effectif ni registre d’exécution.
Conserver ce refus jusqu’à qualification de l’ensemble du chemin.


---

## 1. Comparatif des deux topologies

| Critère | `HA-Warm-Recovery` (`overlays/dev`, `overlays/qa`) | `HA-Active` (`overlays/prod-ha`) |
| :--- | :--- | :--- |
| **Niveau HA OVPT** | Niveau 4 — Exemption explicite mono-écrivain (`EXEMPT` dans `verify-k8s-ha.py`) | Niveau 1 (`unleash-web`: `HA-Stateless`) + Niveau 2 (`unleash-daemon`: `HA-Coordinator`) |
| **Topologie Pods** | 1 Pod unique (`unleashd` + `unleash-web` via UDS `0600`, `replicas: 1`, `strategy: Recreate`) | 3 Pods `Deployment/unleash-web` (`replicas: 3`, `PDB minAvailable: 2`, `RollingUpdate maxUnavailable: 0`), chacun co-localisant `unleashd` et `unleash-web` (UDS `0600` sur `emptyDir` RAM `unleash-rdv`). Bail demandé ; `unleashd` le refuse tant que HYP-UNL-009 reste ouvert. |
| **Sessions Web OIDC** | Magasin opaque serveur en RAM (`SessionStore`, cookie `__Host-unleash_session`) | Cookies signés **HMAC-SHA256** (`session_signing_key_file`, `0400`, `>= 32` octets) + registre partagé de révocations (`session_revocation_file`, atomique `0600`) |
| **Anti-double exécution** | Verrou OS exclusif `AuthorityLock` + `strategy: Recreate` (`INV-032`) | Modèle de bail en mémoire seulement. Aucune exclusion inter-Pods établie. |
| **Stockage** | SQLite WAL sur `emptyDir` local + instantanés atomiques monotones NFS (`--persist-sync-interval-secs 3`) | Répertoires locaux distincts. Backend partagé indisponible sur le chemin de démarrage. |
| **RPO cible** | 0 s sur arrêt gracieux, 3 s sur perte du Pod. À mesurer avec la charge et le stockage réels. | Aucune garantie tant que la persistance partagée manque. |
| **RTO cible** | Moins de 30 s, à mesurer après restauration. | Zéro erreur HTTP et bascule en moins de 15 s, à démontrer. |
| **Sécurité** | `PodSecurity restricted`, UID 1000, `readOnlyRootFilesystem: true`, 0 TCP sur `unleashd` (`INV-032`), 0 secret exposé (`INV-052`) | Idem + `Role` minimal scopé sur le seul `Lease` nommé `unleash-scheduler-leader` |

---

## 2. Profil `HA-Warm-Recovery` (homelab DEV & QA)

Défini dans [`deploy/k8s/base/deployment.yaml`](../deploy/k8s/base/deployment.yaml) et les overlays [`deploy/k8s/overlays/dev/`](../deploy/k8s/overlays/dev/kustomization.yaml) et [`deploy/k8s/overlays/qa/`](../deploy/k8s/overlays/qa/kustomization.yaml) :

- **Exemption explicite et traçable** : le `Deployment/unleash` porte les annotations normatives `ovpt.io/ha-tier: "HA-Warm-Recovery"`, `ovpt.io/ha-exemption-reason`, `ovpt.io/ha-rpo-graceful: "0s"`, `ovpt.io/ha-rpo-sigkill: "3s"` et `ovpt.io/ha-rto-target: "30s"`, ainsi que le label `app: unleash` attendu par `verify-k8s-ha.py --pod-kill --env qa --target unleash`.
- **Arrêt et publication finale**
  - `unleash-web` exécute `lifecycle.preStop` (`sleep 5`) pour laisser Traefik vider les requêtes HTTP en cours avant `SIGTERM` (`DRN=Y` dans l'audit HA).
  - À réception du signal, `unleash-web` cesse d’accepter des connexions, ferme ses flux SSE et donne jusqu’à cinq secondes aux réponses HTTP déjà engagées avant d’interrompre celles encore en cours.
  - Après `SIGTERM`, `unleashd` demande le drainage et tente la dernière synchronisation de SQLite vers `/var/lib/unleash-persist`. Un rapport absent, partiel ou inconnu, une interruption de la tâche périodique ou un échec de copie finale donnent une sortie en erreur. Une copie réussie conserve une erreur antérieure.
  - Avant de réutiliser le volume après un échec, vérifier `current`, le marqueur `COMPLETE.json` et la position du dernier événement engagé. La fenêtre de 60 secondes dépend du temps de drainage et des E/S. Mesurer la perte éventuelle sur le volume réel.
- **Reprise rapide (`RTO < 30 s`)** : `startupProbe` cadencée à `1 s` (`failureThreshold: 30`), `readinessProbe` à `5 s` et `livenessProbe` à `15 s` sur les deux conteneurs (`unleash status` IPC borné côté `unleashd` et `/api/v1/healthz` côté `unleash-web`).

### Qualification QA (`HA-Warm-Recovery`)

Le contrôle 10b vérifie l’identifiant et le nom du projet renvoyés par `GetProject` après remplacement. Le contrôle 10b ne mesure ni l’époque ni la séquence. La présence du projet, un marqueur d’instantané et le délai d’attente des sondes ne quantifient ni les écritures perdues ni le temps de reprise métier.

Pour établir la continuité du journal, conservez séparément le reçu de la dernière génération publiée et relue avant l’interruption ainsi que celui de la base effectivement reprise. Vérifiez la même lignée, le même flux et l’identité de l’événement à la dernière séquence publiée. En cas de repère manquant, signalez la continuité comme non établie. Rapprochez ensuite les derniers accusés d’écriture des opérations réellement retrouvées et chronométrez la première opération métier réussie.

Après un redémarrage, comparez séparément l’époque et la séquence dans le même flux. Par exemple, la publication de (4, 19) après (3, 20) doit échouer avec `StaleFence` et laisser `current` intact.

En cas de perte du lien `current`, la publication et la restauration comparent les positions des générations vérifiées. Ne déduisez pas leur ordre du seul nom de répertoire. Une divergence de lignée ou deux positions incomparables nécessitent une réconciliation hors ligne.

La rotation conserve le nouvel actif et le dernier repli validé par empreinte et contrôle SQLite. Une génération illisible encore dans la fenêtre nominale reste disponible pour le diagnostic et ne compte pas comme repli.

Lancez `--hydrate-only` avant tout démarrage du daemon sur un disque local réservé à cette instance. Une seconde passe reprend les fichiers identiques et complète les absents. Si la base locale est intègre (WAL rejoué), de même lignée et au moins aussi avancée que la génération publiée, c’est-à-dire publiable par-dessus elle, elle est conservée telle quelle : un arrêt brutal ne bloque donc pas la relance de l’init sur le même disque. Sinon, si une base ou un objet diffère, ou si un fichier SQLite annexe subsiste, conservez le disque et rapprochez-le du dernier état publié avant de reprendre. L’installation atomique de chaque fichier nécessite les liens physiques sur le disque local.

```sh
source ~/homelab-k8s/env.sh
# 1. Audit déclaratif & live (0 GAP attendu sur unleash, PRB=Y, DRN=Y, EXEMPT HA-Warm-Recovery)
python3 -B ../ovtp-ops/scripts/verify-k8s-ha.py --audit-only --env qa

# 2. Test de panne réelle sous rafale HTTPS continue
python3 -B ../ovtp-ops/scripts/verify-k8s-ha.py --pod-kill --env qa --target unleash

# 3. Contrôle 10b de présence du projet après remplacement
python3 -B tools/e2e/verify_k8s_unleash.py --env qa --compare-dev
```

---

## 3. Profil `HA-Active` (Production HA — `deploy/k8s/overlays/prod-ha/`)

Dans l’[overlay](../deploy/k8s/overlays/prod-ha/kustomization.yaml), chaque Pod
de `Deployment/unleash-web` co-localise `unleashd` et sa façade `unleash-web`
(`--socket /run/unleash-rdv/rdv/daemon.sock` sur l’`emptyDir` RAM partagé
`unleash-rdv`), comme le Pod DEV/QA. Conformément à `INV-032`, le daemon
n’expose aucun port TCP et une façade ne joint que le daemon de son propre Pod.
L’overlay déclare également le PVC RWX du registre de révocation
(`unleash-web-revocations-rwx`), la `NetworkPolicy` réservant TCP 7432 à
Traefik, l’`IngressRoute` TLS (`unleash.prod.k8s.home.arpa`) et le `Certificate`
associé. **Tant que `UNLEASH_HA_MODE=active_lease` reste refusé au démarrage
(`HYP-UNL-009`), aucun Pod ne devient Ready : ce comportement fail-closed est
voulu** pour interdire plusieurs écrivains SQLite locaux indépendants.

1. **Façade Web**
   - Le manifeste demande **trois réplicas** (`replicas: 3`) répartis sur des nœuds distincts (`topologySpreadConstraints`, `DoNotSchedule`) et un `PodDisruptionBudget` à **`minAvailable: 2`** (`maxUnavailable: 1`), conforme au standard Production de `ovtp-ops/docs/ha-contract.md`. La dispersion et le drainage doivent être mesurés sous trafic.
   - **Connexion OIDC entre réplicas** (`OPUS-025`). La transaction de connexion (`state`, `nonce`, `code_verifier`) voyage scellée (AES-256-GCM, clé dérivée par HKDF de `session_signing_key_file`, TTL 5 min) dans le cookie `__Host-unleash_oidc_tx` (`HttpOnly; Secure; SameSite=Lax; Path=/`, sans `Domain`) : `/api/v1/auth/oidc/login` et `/api/v1/auth/oidc/callback` peuvent être servis par deux réplicas différents, sans affinité de session. Sans `session_signing_key_file`, la clé reste propre au processus et le callback doit revenir sur le Pod du login. La cible `cargo test --locked -p unleash-web --test oidc_pkce_jwks t_opus_025` vérifie un login amorcé sur le Pod A et terminé sur le Pod B (clé étrangère, cookie altéré, autre `state` et rejeu refusés `401`).
   - **Sessions OIDC & révocation partagée entre réplicas**. Activer `session_signing_key_file` (clé hexadécimale `>= 32` octets montée en `0400` RAM) et `session_revocation_file` (registre atomique `0600` partagé entre réplicas contenant uniquement les `session_id` non secrets et leur date d'expiration) dans `[web]`. Une déconnexion sur le Pod A révoque immédiatement le cookie signé — y compris s'il était déjà en cache local sur le Pod B — et survit au redémarrage.
   - `ha_multi_pod` et `m48_ha_3pods_revocation_and_sse_isolation` branchent plusieurs façades sur **un seul** daemon de test partagé. Ils prouvent la portabilité des cookies signés (`0x 5xx`, rejet clé/altération `401`) et la révocation croisée entre processus Web, pas la bascule entre Pods portant chacun leur daemon. Qualifier séparément la bascule sur un cluster 3 nœuds sous trafic réel.
   - **Limitation de débit locale au processus (`OPUS-164`)**. Les compteurs `AuthRateLimiter` et `IpWindowRateLimiter` de `unleash-web` (`60 req/min/IP` par défaut sur `/api/v1/auth/oidc/login` et `/api/v1/auth/auto-session`, verrouillage progressif sur échec OTP/mot de passe) sont stockés en mémoire par processus : en topologie multi-réplicas `prod-ha` à `N` réplicas sans affinité, le plafond effectif avant blocage est **`N × limite_par_réplica`** et remis à zéro au redémarrage d'un Pod. Les plafonds SSE (`max_concurrent_sse_per_session`, `max_concurrent_sse_global`) protègent les ressources de chaque processus. En production multi-réplicas, compléter ces garde-fous locaux par un `Middleware` Traefik/edge rate-limit global en amont.

2. **Coordination**
   - Les variables du déploiement, le RBAC et les durées 15/10/2 s décrivent une élection souhaitée. Le test `t_ha_leader_election` utilise une horloge et un magasin en mémoire. Il reste à lier l’acquisition, le renouvellement, le contrôle du jeton avant chaque effet et la libération au véritable bail partagé.
   - Le démarrage ordinaire accepte uniquement SQLite. Les modules MySQL expérimentaux ne fournissent aucune continuité sur ce chemin. Le bus NATS JetStream de l’ADR-26 appartient à AIFM C12. Il ne remplace ni le ledger ni l’IPC du daemon.
   - Avant promotion, établir une autorité durable commune, tester une partition, un ancien leader retardé et une extinction sous charge. Exiger zéro double effet et mesurer les délais réels.

### Contrôle de rendu Kustomize (`prod-ha`)

Prérequis cluster avant tout déploiement `prod-ha` : Secrets `ovtp-identity-oidc-secret` et `unleash-web-session-signing-key`, ConfigMap `ovtp-identity-config`, `ClusterIssuer`, StorageClass RWX confirmée par `ovtp-ops` et redirect URI Keycloak `https://unleash.prod.k8s.home.arpa/*`.

```sh
kubectl kustomize deploy/k8s/overlays/prod-ha >/dev/null
python3 -B -m unittest -v tools.test_k8s_persistence.ProdHaOverlayTopologyTests
```

Voir aussi :
- [Guide de déploiement général](deployment.md)
- [Guide opérateur Kubernetes DEV & QA](../deploy/k8s/README.md)
- [Interface Web & SSO OIDC](web-and-oidc.md)
