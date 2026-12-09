# OVPT Unleash — Guide opérateur Kubernetes (DEV & QA)

Déploiement Kustomize d'OVPT Unleash (`unleashd` + `unleash-web` BFF OIDC) sur les clusters homelab Kubernetes **DEV** (`unleash.dev.k8s.home.arpa`) et **QA** (`unleash.qa.k8s.home.arpa`), adossé au Keycloak 26.8.2 mutualisé `ovtp-ops` (`realm unleash`).

## 1. Architecture et invariants de sécurité

Le pod unique `Deployment/unleash` (`replicas: 1`, `strategy: Recreate`) respecte les invariants suivants :

- **`INV-032` (isolation daemon / BFF) & `REQ-CORE-001` (SQLite WAL local)** :
  - `unleashd` n'ouvre **aucun port TCP** et expose uniquement un socket Unix `0600` dans un `emptyDir` RAM privé (`/run/unleash-rdv/rdv/daemon.sock`).
  - `REQ-CORE-001` interdit l'ouverture directe de SQLite WAL sur `nfs4`. Comme la plateforme homelab ne fournit actuellement que des volumes NFS (`truenas-nfs-dev` / `truenas-nfs-qa`, sans CSI bloc), `unleashd` exécute son ledger SQLite WAL sur un volume local XFS (`emptyDir` `unleash-local` 4 GiB monté sur `/var/lib/unleash`) et synchronise avec le PVC TrueNAS NFS (`unleash-data`, `ReadWriteOnce`, `strategy: Recreate`, monté sur `/var/lib/unleash-persist`) :
    - au démarrage, `init-unleashd-dirs` hydrate `/var/lib/unleash/data` depuis `/var/lib/unleash-persist/data` s'il existe ;
    - à l'arrêt propre (`SIGTERM`/`SIGINT`, `terminationGracePeriodSeconds: 60`), le wrapper attend le checkpoint WAL complet et la sortie d'`unleashd`, puis bascule atomiquement la copie vers `/var/lib/unleash-persist/data` (`data.next.$$` → échange → suppression de `data.old.$$`).
    - *Compromis de reprise après crash* : toute mise à jour ou redémarrage propre préserve 100 % du ledger sur TrueNAS NFS ; en cas de panne matérielle brutale d'un nœud sans `SIGTERM`, le redémarrage repart du dernier instantané NFS synchronisé (jusqu'à l'ajout éventuel d'un CSI bloc).
  - `unleash-web` (port TCP interne `7432`) ne monte **jamais** `unleash-local` ni `unleash-data` et ne sert que les routes fermées `/api/v1/*` + les assets statiques `/usr/share/unleash-web/dist`.
- **`INV-052` (confinement des secrets)** :
  - Zéro secret dans Git, les ConfigMaps, les variables d'environnement ou l'image conteneur publique (`.dockerignore` exclut `.env*`, `.state/`, `*.pem`, `*.key`, `*.crt`, `*.sqlite*`, `deploy/`).
  - Un initContainer dédié (`init-unleash-web-secrets`, sans accès à `unleash-data`) copie `OIDC_CLIENT_SECRET` depuis le Secret pré-provisionné `ovtp-identity-oidc-secret` vers un `emptyDir` RAM privé (`/run/unleash/secrets/unleash_oidc_client_secret`, mode `0400`). `unleashd` ne monte jamais ce volume ni le Secret OIDC.
  - Les cookies de session sont opaques (`__Host-unleash_session`, `HttpOnly; Secure; SameSite=Strict`) ; aucun jeton OIDC n'est exposé au navigateur.
- **`INV-046`** : l'image runtime (`deploy/k8s/Dockerfile`, `linux/amd64`) ne copie jamais `.claude/`.
- **Durcissement PodSecurity `restricted`** : `runAsNonRoot: true`, `UID/GID 1000`, `readOnlyRootFilesystem: true`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, `seccompProfile: RuntimeDefault`, `automountServiceAccountToken: false` sur le `ServiceAccount` et le pod.
- **Routage Traefik & SSE** : `Certificate/unleash-web-tls` (`ClusterIssuer homelab-ca`), `IngressRoute` sur `websecure` (HTTP → HTTPS 301 global), `ServersTransport` sans timeout d'en-tête et `flushInterval: 1ms` pour `/api/v1/events`, `Middleware` anti-spoofing (`Forwarded`, `X-Forwarded-User/Groups/Email` vidés, `X-Powered-By` supprimé ; HSTS/CSP/COOP émis en occurrence unique par `unleash-web`).

## 2. Stratégie 2 registres OCI & CI/CD (`linux/amd64`, immuable)

OVPT Unleash (open source, licence `Apache-2.0`) suit l'architecture 2 niveaux validée sur le homelab :

| Environnement | Registre & image | Visibilité | Pull secret K8s | Politique d'immuabilité |
| :--- | :--- | :--- | :--- | :--- |
| **K8s DEV** (`--context dev`) | `registry.k8s.home.arpa/dev/unleash:sha-<short-sha>@sha256:…` (Harbor LAN `192.168.1.201`, scan Trivy auto, rétention des 5 derniers tags) | Privé LAN | `ovtp-registry-pull` (déjà provisionné dans `unleash` par `ovtp-ops`, référencé via `imagePullSecrets` dans `overlays/dev/patches-dev.yaml` car `Deployment/unleash` utilise `ServiceAccount/unleash`) | Tag traçable `sha-<short-sha>` + digest `@sha256:…` |
| **K8s QA** (`--context qa`) | `docker.io/ovpt/unleash:sha-<short-sha>@sha256:…` (Docker Hub public ; miroir CI identique sur `ghcr.io/needdoliprane/unleash`) | **Public** (`is_private: false`, open source Apache-2.0) | **Aucun** (`imagePullSecrets` non requis en QA) | Tag immuable (jamais `:latest`) + digest `@sha256:…` obligatoire (`ValidatingAdmissionPolicy qa-immutable-images`) |

- **Parité binaire DEV ↔ QA** : le même manifeste `linux/amd64` (même digest `@sha256:…`, `--provenance=false --sbom=false`) est poussé vers Harbor DEV et vers Docker Hub public `docker.io/ovpt/unleash`, afin que `verify_k8s_unleash.py --env qa --compare-dev` prouve l'identité exacte de `imageID` entre DEV et QA sans coupler QA au réseau Harbor DEV.
- **Double publication CI/CD (`.github/workflows/container-image.yml`)** :
  - Publie systématiquement sur `ghcr.io/needdoliprane/unleash` (via `GITHUB_TOKEN`, compatible PR/forks).
  - Active automatiquement la double publication vers `docker.io/ovpt/unleash` (mêmes tags immuables `sha-<short-sha>`, `<version>` sur GitHub Release, labels OCI `org.opencontainers.image.{source,revision,licenses=Apache-2.0}`, même digest `@sha256:…` publié dans `$GITHUB_STEP_SUMMARY`) dès que les deux secrets GitHub Repository suivants sont configurés :
    - `DOCKERHUB_USERNAME` : identifiant Docker Hub autorisé sur l'organisation `ovpt`.
    - `DOCKERHUB_TOKEN` : Personal Access Token Docker Hub scopé **Read & Write** sur l'organisation `ovpt` (jamais committé ni journalisé).
- **Build & push local depuis le Mac (`--platform linux/amd64`)** :

  ```bash
  # 1. Connexion Harbor DEV via le robot push du Trousseau macOS (sans jamais afficher le secret)
  security find-generic-password -s homelab-harbor-dev-push -a 'robot$dev+mac-push' -w \
    | docker login registry.k8s.home.arpa -u 'robot$dev+mac-push' --password-stdin

  # 2. Build linux/amd64 immuable + push Harbor DEV (et Docker Hub public ovpt/unleash)
  SHORT_SHA="$(git rev-parse --short=8 HEAD)"
  FULL_SHA="$(git rev-parse HEAD)"
  BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  docker buildx build --platform linux/amd64 --provenance=false --sbom=false \
    -f deploy/k8s/Dockerfile \
    --build-arg VCS_REF="${FULL_SHA}" \
    --build-arg IMAGE_VERSION="sha-${SHORT_SHA}" \
    --build-arg BUILD_DATE="${BUILD_DATE}" \
    -t "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}" \
    -t "docker.io/ovpt/unleash:sha-${SHORT_SHA}" \
    --push .

  # 3. Promotion sans reconstruction Harbor DEV -> Docker Hub public (parité @sha256:… garantie)
  # (une fois le dépôt public docker.io/ovpt/unleash créé)
  docker buildx imagetools create \
    -t "docker.io/ovpt/unleash:sha-${SHORT_SHA}" \
    "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}@sha256:<digest-linux-amd64>"
  ```

## 3. Séparation des responsabilités (RACI avec `ovtp-ops`)

| Périmètre | Propriétaire | Objets concernés |
| :--- | :--- | :--- |
| **Socle plateforme & identité** | **`ovtp-ops`** (ne jamais créer ni modifier depuis Unleash) | `Namespace/unleash` (labels `pod-security.kubernetes.io/enforce: restricted`, `homelab.k8s/immutable-images: required`), `NetworkPolicy/ovtp-app-baseline`, `ConfigMap/ovtp-identity-config` (`ca.crt`, URLs, clés Harbor), `Secret/ovtp-identity-oidc-secret`, `Secret/ovtp-registry-pull` (DEV), `ovtp-identity` (Keycloak), namespaces système |
| **Charge applicative Unleash** | **Unleash (`deploy/k8s/`)** | `ServiceAccount/unleash`, `PersistentVolumeClaim/unleash-data`, `ConfigMap/unleash-web-config-*`, `Deployment/unleash`, `Service/unleash-web`, `Certificate/unleash-web-tls`, `ServersTransport/unleash-web-sse`, `Middleware/unleash-web-headers`, `IngressRoute/unleash-web` |

## 4. Déploiement sur DEV (`--context dev`, Harbor LAN)

> **Rappel shell** : chaque commande doit sourcer `~/homelab-k8s/env.sh` dans le **même appel** et spécifier explicitement `--context dev` ou `--context qa`.

1. Épingler le tag immuable et le digest `linux/amd64` poussés sur Harbor DEV dans `deploy/k8s/overlays/dev/kustomization.yaml` :

   ```yaml
   images:
     - name: ghcr.io/needdoliprane/unleash
       newName: registry.k8s.home.arpa/dev/unleash
       newTag: sha-<short-sha>
       digest: sha256:<digest-linux-amd64>
   ```

   (`deploy/k8s/overlays/dev/patches-dev.yaml` attache déjà `imagePullSecrets: [{ name: ovtp-registry-pull }]` sur `Deployment/unleash`.)

2. Contrôler le rendu Kustomize, le `dry-run=server` et appliquer :

   ```bash
   source ~/homelab-k8s/env.sh && \
     kubectl kustomize deploy/k8s/overlays/dev >/dev/null && \
     kubectl --context dev apply --dry-run=server -k deploy/k8s/overlays/dev && \
     kubectl --context dev apply -k deploy/k8s/overlays/dev
   ```

3. Attendre le démarrage et vérifier l'état du pod, du PVC (`truenas-nfs-dev`, reclaim `Delete`) et du certificat :

   ```bash
   source ~/homelab-k8s/env.sh && \
     kubectl --context dev -n unleash rollout status deploy/unleash --timeout=240s && \
     kubectl --context dev -n unleash get pods,pvc,certificate,ingressroute
   ```

4. Qualifier de bout en bout (TLS strict, OIDC PKCE S256, RBAC fail-closed, API/SQLite NFS, SSE, logout, zéro fuite de secret) :

   ```bash
   python3 -B tools/e2e/verify_k8s_unleash.py --env dev
   ```

## 5. Promotion par digest immuable DEV → QA (`--context qa`, Docker Hub public `ovpt/unleash`)

On promeut uniquement l'artefact qualifié en DEV — **jamais** les secrets, ni la configuration, ni les données (le PVC QA utilise `truenas-nfs-qa` avec reclaim `Retain` ; ne jamais supprimer le PVC ou le namespace QA sans accord explicite de Louis). QA ne dépend jamais de Harbor DEV et tire depuis le dépôt public `docker.io/ovpt/unleash` sans `imagePullSecret`.

1. Relever le digest exact exécuté en DEV :

   ```bash
   source ~/homelab-k8s/env.sh && \
     kubectl --context dev -n unleash get pod -l app.kubernetes.io/name=unleash \
       -o jsonpath='{.items[0].status.containerStatuses[0].imageID}{"\n"}'
   ```

2. Reporter ce **même** tag immuable et ce **même** digest `sha256:...` sur `docker.io/ovpt/unleash` dans `deploy/k8s/overlays/qa/kustomization.yaml` (requis par `ValidatingAdmissionPolicy qa-immutable-images` et la parité DEV ↔ QA) :

   ```yaml
   images:
     - name: ghcr.io/needdoliprane/unleash
       newName: docker.io/ovpt/unleash
       newTag: sha-<short-sha>
       digest: sha256:<digest-linux-amd64>
   ```

3. Valider côté serveur (`qa-immutable-images` + `PodSecurity restricted`), appliquer et attendre le rollout :

   ```bash
   source ~/homelab-k8s/env.sh && \
     kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa && \
     kubectl --context qa apply -k deploy/k8s/overlays/qa && \
     kubectl --context qa -n unleash rollout status deploy/unleash --timeout=240s
   ```

4. Qualifier QA et contrôler la parité de digest + l'isolation des sessions entre DEV et QA :

   ```bash
   python3 -B tools/e2e/verify_k8s_unleash.py --env qa --compare-dev
   ```

5. En cas d'incident sur QA, retour arrière immédiat sur la révision précédente :

   ```bash
   source ~/homelab-k8s/env.sh && kubectl --context qa -n unleash rollout undo deploy/unleash
   ```

## 6. Accès navigateur depuis le Mac de Louis (actions opérateur locales)

Il n'y a pas de DNS wildcard local. Les commandes ci-dessous modifient le poste de travail et doivent être exécutées volontairement par l'opérateur :

1. **Résolution locale (`/etc/hosts`)** — ajouter les entrées DEV (`192.168.1.215`) et QA (`192.168.1.230`) :

   ```bash
   sudo sh -c 'cat <<EOF >> /etc/hosts
   192.168.1.215 unleash.dev.k8s.home.arpa sso.dev.k8s.home.arpa
   192.168.1.230 unleash.qa.k8s.home.arpa sso.qa.k8s.home.arpa
   EOF'
   ```

2. **Confiance TLS des CA privées** (attention : ces CA homelab n'ont pas de `Name Constraints` ; Firefox gère son propre magasin de certificats) :

   ```bash
   security add-trusted-cert -r trustRoot -k ~/Library/Keychains/login.keychain-db ~/homelab-k8s/config/dev/ca/homelab-dev-ca.crt
   security add-trusted-cert -r trustRoot -k ~/Library/Keychains/login.keychain-db ~/homelab-k8s/config/qa/ca/homelab-qa-ca.crt
   ```

3. **Contrôle rapide sans modifier le Mac (`curl` TLS strict)** :

   ```bash
   curl -fsSI --cacert ~/homelab-k8s/config/dev/ca/homelab-dev-ca.crt \
     --resolve unleash.dev.k8s.home.arpa:443:192.168.1.215 \
     https://unleash.dev.k8s.home.arpa/api/v1/auth/status

   curl -fsSI --cacert ~/homelab-k8s/config/qa/ca/homelab-qa-ca.crt \
     --resolve unleash.qa.k8s.home.arpa:443:192.168.1.230 \
     https://unleash.qa.k8s.home.arpa/api/v1/auth/status
   ```
