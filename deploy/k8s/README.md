# OVPT Unleash — Guide opérateur Kubernetes (DEV & QA)

Déploiement Kustomize d'OVPT Unleash (`unleashd` + `unleash-web` BFF OIDC) sur les clusters homelab Kubernetes **DEV** (`unleash.dev.k8s.home.arpa`) et **QA** (`unleash.qa.k8s.home.arpa`), adossé au Keycloak 26.8.2 mutualisé `ovtp-ops` (`realm unleash`). Pour le comparatif complet **`HA-Warm-Recovery`** (homelab DEV/QA) vs **`HA-Active`** (`overlays/prod-ha`, cible non qualifiée : 3 Pods `unleashd` + `unleash-web` co-localisés, `PDB`, `Lease` demandé et refusé au démarrage), voir [`docs/deployment-ha.md`](../../docs/deployment-ha.md).

## 1. Architecture et invariants de sécurité

Le pod unique `Deployment/unleash` (`replicas: 1`, `strategy: Recreate`) respecte les invariants suivants :

- **`INV-032` (isolation daemon / BFF) & `REQ-CORE-001` (SQLite WAL local)** :
  - `unleashd` n'ouvre **aucun port TCP** et expose uniquement un socket Unix `0600` dans un `emptyDir` RAM privé (`/run/unleash-rdv/rdv/daemon.sock`).
  - `REQ-CORE-001` interdit l'ouverture directe de SQLite WAL sur `nfs4`. Comme la plateforme homelab ne fournit actuellement que des volumes NFS (`truenas-nfs-dev` / `truenas-nfs-qa`, sans CSI bloc), `unleashd` exécute son ledger SQLite WAL sur un volume local XFS (`emptyDir` `unleash-local` 4 GiB monté sur `/var/lib/unleash`) et synchronise avec le PVC TrueNAS NFS (`unleash-data`, `ReadWriteOnce`, `strategy: Recreate`, monté sur `/var/lib/unleash-persist`) :
    - au démarrage, `init-unleashd-dirs` hydrate `/var/lib/unleash/data` depuis `/var/lib/unleash-persist/data` s'il existe ;
    - à l'arrêt propre (`SIGTERM`/`SIGINT`, `terminationGracePeriodSeconds: 60`), le wrapper attend le checkpoint WAL complet et la sortie d'`unleashd`, puis bascule atomiquement la copie vers `/var/lib/unleash-persist/data` (`data.next.$$` → échange → suppression de `data.old.$$`).
    - *Compromis de reprise après crash* : toute mise à jour ou redémarrage propre préserve 100 % du ledger sur TrueNAS NFS ; en cas de panne matérielle brutale d'un nœud sans `SIGTERM`, le redémarrage repart du dernier instantané NFS synchronisé (jusqu'à l'ajout éventuel d'un CSI bloc).
    - *Restauration en ligne indisponible* : avec `--persist-sync-dir`, `unleashd` refuse `RestoreBackup` (Paramètres → Sauvegardes) avant toute barrière, avec `CAPABILITY_UNAVAILABLE`. La base restaurée sous `restored/<cid>` serait perdue avec l'`emptyDir`, et la source, figée en `read_only_recovery`, serait réhydratée à chaque pod. La V1 ne livre aucune procédure de restauration K8s.
    - *Écrivain unique imposé* : `unleashd` refuse de démarrer (`HA_COORDINATOR_UNAVAILABLE`) si `UNLEASH_STORAGE_BACKEND` vaut autre chose que `sqlite`, ou si `UNLEASH_NATS_URL` ou une variable `UNLEASH_HA_*` autre que `UNLEASH_HA_MODE` est définie, car aucun de ces réglages n'est câblé. Un overlay `prod-ha` privé de `UNLEASH_HA_MODE` ne démarre donc pas deux écrivains SQLite locaux.
  - `unleash-web` (port TCP interne `7432`) ne monte **jamais** `unleash-local` ni `unleash-data` et ne sert que les routes fermées `/api/v1/*` + les assets statiques `/usr/share/unleash-web/dist`.
- **`INV-052` (confinement des secrets)** :
  - Zéro secret dans Git, les ConfigMaps, les variables d'environnement ou l'image conteneur publique (`.dockerignore` exclut `.env*`, `.state/`, `*.pem`, `*.key`, `*.crt`, `*.sqlite*`, `deploy/`).
  - Un initContainer dédié (`init-unleash-web-secrets`, sans accès à `unleash-data`) copie `OIDC_CLIENT_SECRET` depuis le Secret pré-provisionné `ovtp-identity-oidc-secret` vers un `emptyDir` RAM privé (`/run/unleash/secrets/unleash_oidc_client_secret`, mode `0400`). `unleashd` ne monte jamais ce volume ni le Secret OIDC.
  - Les cookies de session sont opaques (`__Host-unleash_session`, `HttpOnly; Secure; SameSite=Strict`) ; aucun jeton OIDC n'est exposé au navigateur.
- **`INV-046`** : l'image runtime (`deploy/k8s/Dockerfile`, `linux/amd64`) ne copie jamais `.claude/`.
- **Surface runtime Distroless Debian 13 (`gcr.io/distroless/cc-debian13:nonroot`, M299 Lot B2) & Supply Chain** :
  - Les 3 stages de `deploy/k8s/Dockerfile` sont épinglés par digest multi-arch : builders Debian 13 Trixie (`node:22-trixie-slim@sha256:8aab0e10…`, `rust:1.94.1-trixie@sha256:652612f0…` — ABI `glibc 2.41` exacte) et runtime final **`gcr.io/distroless/cc-debian13:nonroot@sha256:14722696…`** (`0C/0H` fixable, `0` instruction `RUN`, `0` shell `sh`/`bash`, `0` `curl`/`wget`/`nc`/`apt`/`apk`/`python3`/`psql`).
  - **Compatibilité PVC NFS QA (`UID/GID 1000:1000`)** : le runtime conserve `USER 1000:1000` (avec `/etc/passwd` et `/etc/group` minimaux déclarant `unleash:1000:1000` aux côtés de `nonroot:65532`) afin de préserver la propriété existante des PVC TrueNAS NFSv4.1 (`truenas-nfs-qa`, `Retain`).
  - **Zéro `/bin/sh` dans les conteneurs Unleash K8s et Compose** : toutes les initialisations (`init-unleashd-dirs`, `init-unleash-web-secrets`, `init-unleashd-dam-bridge`, `init-unleashd-llm-tls`, `prepare-rendezvous-dir`), l'attente de socket (`unleash web serve --wait-for-socket-ms 50000`), l'amorçage Airgap (`postStart`) et les inspections/sondes runtime utilisent les sous-commandes Rust natives `unleash runtime {init-dirs,stage-secrets,bootstrap-airgap-provider,probe-http,probe-tcp,inspect-runtime,inspect-persist,init-compose-local}` ; les hooks `preStop` utilisent le `sleep` natif Kubernetes (`lifecycle.preStop.sleep: { seconds: 5 }`). (Dans `deploy/web/compose.ovtp-ops*.yaml`, le conteneur tiers `nginx:stable-alpine` conserve son propre healthcheck Alpine distinct des conteneurs Unleash.)
  - **Note de bascule Phase 1 → Phase 2** : en Phase 1, les overlays QA conservent le digest épinglé existant (`qa-immutable-images` vert) ; en Phase 2, promouvoir le nouveau digest distroless (porteur des sous-commandes `unleash runtime`) conjointement à l'application des manifestes mis à jour.
  - **Suppression intentionnelle de `git` dans le runtime K8s** : aucun dépôt Git local n'est monté dans le pod Kubernetes (`readOnlyRootFilesystem: true`, PVC dédié au ledger SQLite WAL). Les quatre binaires Rust (`unleashd`, `unleash`, `unleash-process-host`, `unleash-agent-worker`) ne lient aucune bibliothèque externe au-delà de `glibc`/`libgcc_s`/`libm` et les IPC Git optionnels renvoient une erreur typée propre.
  - **Interdiction stricte des images GUI locales (`unleash-qualif-v1-nativegui`)** : l'image WebKit2GTK locale est strictement réservée aux tests locaux isolés hors réseau et ne doit jamais servir de base à `ovpt/unleash-runtime:local` ni à aucun déploiement K8s / GHCR / Docker Hub (`tools/e2e/stage_ovtp_ops_stack.py` construit par défaut depuis `deploy/k8s/Dockerfile` et échoue fermé sur tout jeton `nativegui`/`webkit2gtk`).
  - **Attestations SBOM + SLSA, porte zéro-shell OCI & Gate Docker Scout** : les builds publiés embarquent `--provenance=mode=max --sbom=true`, passent le contrôle bloquant d'absence de shell sur les couches OCI (`tools/ci/oci_promote.py:assert_distroless_zero_shell`) et le contrôle `docker scout cves --platform linux/amd64 --only-severity critical,high --only-fixed --exit-code` (`0 Critical / 0 High fixable`) avant publication.
- **Durcissement PodSecurity `restricted`, VAP `ovpt-pod-runtime-hardening`, Cilium L7 & gVisor (`M299` Lot B1..B5)** :
  - **B1 (TLS)** : aucun client ni BFF ne monte de clé privée serveur `tls.key` (`unleash-web-tls` et `unleash-web-demo-tls` sont exclusivement consommés par Traefik `IngressRoute` ; `ovtp-ca` ne projette que `ca.crt` depuis un `ConfigMap` ; `ovtp-local-llm-client-tls` et `unleash-dam-bridge` sont des identités clients mTLS confinées au seul `unleashd`).
  - **B3 (Micro-segmentation & `CiliumNetworkPolicy` L7)** : en Cloud (`overlays/dev`, `overlays/qa`, `overlays/prod-ha`), `CiliumNetworkPolicy/unleash-cloud-egress-cnp` (et `unleash-web-ha-egress-cnp`) sélectionnent uniquement le rôle (`app.kubernetes.io/component: remote-web-ui`, zéro `podSelector: {}`), autorisent le proxy DNS Cilium (`kube-system/kube-dns:53`, `rules.dns: [{matchPattern: "*"}]`) et restreignent la sortie HTTPS `443` aux seuls FQDNs fournisseurs LLM (`toFQDNs`, zéro `0.0.0.0/0`). En Airgap (`unleash-airgap`), zéro egress Internet et filtrage DNS L7 exclusif par `CCNP/ovtp-airgap-dns-l7` (`CLD-011`).
  - **B4 (`runtimeClassName: gvisor`)** : les ateliers confinés `ai-guard` (`persistent-unleash-workspace`) et missions `worker-v2` tournent sous `gvisor` en DEV & QA ; `overlays/prod-ha` active `runtimeClassName: gvisor` ; `overlays/dev-gvisor` fournit un overlay opt-in de qualification DEV ; `base/deployment.yaml` documente explicitement l'exception `runc` (`ovpt.io/runtime-class-policy: runc-exception`) tant que le cycle SQLite WAL + NFSv4.1 `PersistWriterLock`/SIGKILL n'est pas qualifié sous `runsc`.
  - **B5 (VAP `ovpt-pod-runtime-hardening`)** : `enableServiceLinks: false`, `readOnlyRootFilesystem: true`, `resources.limits.ephemeral-storage` (y compris `initContainers`), `emptyDir.sizeLimit`, `runAsNonRoot: true`, `UID/GID 1000`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, `seccompProfile: RuntimeDefault`, `automountServiceAccountToken: false` validés à `0 warning` sur 100 % des overlays DEV, QA, Airgap, Démo, `prod-ha`, `dev-gvisor` et ESO.
- **Routage Traefik & SSE** : `Certificate/unleash-web-tls` (`ClusterIssuer homelab-ca`), `IngressRoute` sur `websecure` (HTTP → HTTPS 301 global), `ServersTransport` sans timeout d'en-tête et `flushInterval: 1ms` pour `/api/v1/events`, `Middleware` anti-spoofing (`Forwarded`, `X-Forwarded-User/Groups/Email` vidés, `X-Powered-By` supprimé ; HSTS/CSP/COOP émis en occurrence unique par `unleash-web`).

## 2. Stratégie 2 registres OCI & CI/CD (`linux/amd64`, immuable)

OVPT Unleash (open source, licence `Apache-2.0`) suit l'architecture 2 niveaux validée sur le homelab :

| Environnement | Registre & image | Visibilité | Pull secret K8s | Politique d'immuabilité |
| :--- | :--- | :--- | :--- | :--- |
| **K8s DEV** (`--context dev`) | `registry.k8s.home.arpa/dev/unleash:sha-<short-sha>@sha256:…` (Harbor LAN `192.168.1.201`, scan Trivy auto, rétention des 5 derniers tags) | Privé LAN | `ovtp-registry-pull` (déjà provisionné dans `unleash` par `ovtp-ops`, référencé via `imagePullSecrets` dans `overlays/dev/patches-dev.yaml` car `Deployment/unleash` utilise `ServiceAccount/unleash`) | Tag traçable `sha-<short-sha>` + digest `@sha256:…` |
| **K8s QA** (`--context qa`) | `docker.io/dolicorp/unleash:sha-<short-sha>@sha256:…` (Docker Hub public `dolicorp/unleash` ; miroir CI identique sur `ghcr.io/ovpt-production/unleash`) | **Public** (`is_private: false`, open source Apache-2.0) | **Aucun** (`imagePullSecrets` non requis en QA) | Tag immuable (jamais `:latest`) + digest `@sha256:…` obligatoire (`ValidatingAdmissionPolicy qa-immutable-images`) |

- **Parité binaire DEV ↔ QA** : le même index OCI `linux/amd64` (même digest `@sha256:…`, avec attestations `--provenance=mode=max --sbom=true`) est publié vers Docker Hub public `docker.io/dolicorp/unleash` (via CI `ubuntu-24.04`) et miroité sans reconstruction vers Harbor DEV (`registry.k8s.home.arpa/dev/unleash`) via `docker buildx imagetools create` (ou inversement Harbor DEV → Docker Hub), afin que `verify_k8s_unleash.py --env qa --compare-dev` prouve l'identité exacte de `imageID` entre DEV et QA sans coupler QA au réseau Harbor DEV.
- **Double publication CI/CD (`.github/workflows/container-image.yml`, runner `ubuntu-24.04`, branches `[main, dev]`)** :
  - Construit un candidat local `linux/amd64` puis bloque la publication sur `0 Critical / 0 High fixable` via **Docker Scout** (`docker-scout v1.30.0` SHA-256 vérifié, `docker scout cves --platform linux/amd64 --only-severity critical,high --only-fixed --exit-code`) dès que `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN` sont configurés (Docker Scout exige une authentification Docker Hub sur les runners GitHub), et bascule sinon sur un gate bloquant **Trivy** (`aquasecurity/trivy-action`, `CRITICAL,HIGH --ignore-unfixed --exit-code 1`) sans jamais désactiver le contrôle CVE pré-publication.
  - Publie systématiquement sur `ghcr.io/ovpt-production/unleash` avec `provenance: mode=max` et `sbom: true` (via `GITHUB_TOKEN`, compatible PR/forks).
  - Active automatiquement la double publication vers `docker.io/dolicorp/unleash` (mêmes tags immuables `sha-<short-sha>`, `dev-<short-sha>`/`main-<short-sha>`, `<version>` sur GitHub Release, labels OCI `org.opencontainers.image.{source,revision,licenses=Apache-2.0}`, attestations SBOM + SLSA `mode=max`, vérification post-push Docker Scout sur la référence immuable `DOCKERHUB_REF` et résumé publié dans `$GITHUB_STEP_SUMMARY`) dès que les deux secrets GitHub Repository suivants sont configurés :
    - `DOCKERHUB_USERNAME` : doit valoir exactement `dolicorp` si `DOCKERHUB_TOKEN` est un OAT (`dckr_oat_*` — validé en fail-fast par le workflow).
    - `DOCKERHUB_TOKEN` : OAT (`dckr_oat_*`) ou PAT Docker Hub **Read & Write** scopé `dolicorp` (jamais committé ni journalisé).
- **Build & push local depuis le Mac (`--platform linux/amd64`)** :

  ```bash
  # 1. Connexion Harbor DEV via le robot push du Trousseau macOS (sans jamais afficher le secret)
  security find-generic-password -s homelab-harbor-dev-push -a 'robot$dev+mac-push' -w \
    | docker login registry.k8s.home.arpa -u 'robot$dev+mac-push' --password-stdin

  # 2. Build linux/amd64 immuable avec attestations SBOM + SLSA + push Harbor DEV
  SHORT_SHA="$(git rev-parse --short=8 HEAD)"
  FULL_SHA="$(git rev-parse HEAD)"
  BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  docker buildx build --platform linux/amd64 --provenance=mode=max --sbom=true \
    -f deploy/k8s/Dockerfile \
    --build-arg VCS_REF="${FULL_SHA}" \
    --build-arg IMAGE_VERSION="sha-${SHORT_SHA}" \
    --build-arg BUILD_DATE="${BUILD_DATE}" \
    -t "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}" \
    --push .

  # 3. Contrôle Docker Scout sur l'image publiée (0 Critical / 0 High fixable + attestations)
  docker scout quickview "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}"
  docker scout cves --platform linux/amd64 --only-severity critical,high --only-fixed --exit-code \
    "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}"

  # 4. Promotion sans reconstruction Harbor DEV <-> Docker Hub public (parité @sha256:… & attestations garanties)
  docker buildx imagetools create \
    -t "docker.io/dolicorp/unleash:sha-${SHORT_SHA}" \
    "registry.k8s.home.arpa/dev/unleash:sha-${SHORT_SHA}@sha256:<digest-oci-index>"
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
     - name: ghcr.io/ovpt-production/unleash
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

4. Qualifier de bout en bout (TLS strict, OIDC PKCE S256, RBAC fail-closed, API/SQLite NFS, SSE, logout, survie au hard-kill, zéro fuite de secret) :

   ```bash
   python3 -B tools/e2e/verify_k8s_unleash.py --env dev \
     --expected-digest sha256:<digest-oci-index>
   # Optionnel : contrôle témoin séparé avant/après perte de pod
   # python3 -B tools/e2e/verify_k8s_unleash.py --env dev --snapshot-project witness
   # python3 -B tools/e2e/verify_k8s_unleash.py --env dev --snapshot-project witness --after-pod-loss
   ```

## 5. Promotion par digest immuable DEV → QA (`--context qa`, Docker Hub public `dolicorp/unleash`)

On promeut uniquement l'artefact qualifié en DEV — **jamais** les secrets, ni la configuration, ni les données (le PVC QA utilise `truenas-nfs-qa` avec reclaim `Retain` ; ne jamais supprimer le PVC ou le namespace QA sans accord explicite de Louis). QA ne dépend jamais de Harbor DEV et tire depuis le dépôt public `docker.io/dolicorp/unleash` (`is_private: false`) sans `imagePullSecret`.

1. Relever le digest exact exécuté en DEV :

   ```bash
   source ~/homelab-k8s/env.sh && \
     kubectl --context dev -n unleash get pod -l app.kubernetes.io/name=unleash \
       -o jsonpath='{.items[0].status.containerStatuses[0].imageID}{"\n"}'
   ```

2. Reporter ce **même** tag immuable et ce **même** digest `sha256:...` sur `docker.io/dolicorp/unleash` dans `deploy/k8s/overlays/qa/kustomization.yaml` (requis par `ValidatingAdmissionPolicy qa-immutable-images` et la parité DEV ↔ QA) :

   ```yaml
   images:
     - name: ghcr.io/ovpt-production/unleash
       newName: docker.io/dolicorp/unleash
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
   python3 -B tools/e2e/verify_k8s_unleash.py --env qa --compare-dev \
     --expected-digest sha256:<digest-oci-index>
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
   192.168.1.215 unleash.dev.k8s.home.arpa unleash-airgap.dev.k8s.home.arpa sso.dev.k8s.home.arpa
   192.168.1.230 unleash.qa.k8s.home.arpa unleash-airgap.qa.k8s.home.arpa sso.qa.k8s.home.arpa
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

## 7. Stack 2 « Airgap B2B » (`namespace: unleash-airgap`, `ovpt.airgap-llm.v1`)

Les overlays [`overlays/homelab-dev-airgap`](overlays/homelab-dev-airgap/kustomization.yaml) et [`overlays/homelab-qa-airgap`](overlays/homelab-qa-airgap/kustomization.yaml) déploient une instance autonome 100 % isolée de la Stack 1 Cloud (`namespace: unleash`) :

- **URLs** : `https://unleash-airgap.dev.k8s.home.arpa` (DEV, MetalLB `192.168.1.215`) et `https://unleash-airgap.qa.k8s.home.arpa` (QA, MetalLB `192.168.1.230`).
- **Isolation stricte** : PVC dédié (`unleash-data` dans `unleash-airgap`), CA privée OVPT uniquement (aucune fusion de racines WebPKI publiques), `NetworkPolicy/unleash-airgap-egress-netpol` sans `ipBlock`, sans CIDR Internet (`0` `0.0.0.0/0`, `0` `::/0`, `0` flux vers la Stack 1 Cloud) et sans règle L4 port `53` (`CLD-011` : filtrage DNS L7 confié exclusivement à `CiliumClusterwideNetworkPolicy/ovtp-airgap-dns-l7`), `0` secret de tirage privé en QA (`docker.io/dolicorp/unleash`), même index OCI `@sha256:…` entre DEV et QA.
- **Identité OIDC** : Keycloak mutualisé `ovtp-identity` (`client_id = unleash-web`, realm `unleash`, origines `*-airgap.{dev,qa}.k8s.home.arpa`). Les sessions `__Host-unleash_session` sont strictement étanches entre `unleash-airgap` et `unleash`.
- **Modèle IA local (`ovtp-local-llm`) & chemin C14 (`ARB-1`)** :
  - `init-unleashd-llm-tls` copie `Secret/ovtp-local-llm-client-tls` vers un tmpfs RAM privé (`0400`, `/run/unleashd/llm-tls/`) monté **uniquement** dans `unleashd` (jamais dans `unleash-web`).
  - `unleash runtime bootstrap-airgap-provider` (hook `postStart` Rust natif idempotent, zéro shell, zéro secret) enregistre le profil `a17a8800-0000-4000-8000-000000000001` (`openai_compatible` / `openai_chat_completions`, `https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1`, modèle `nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB`, `auth: none` + mTLS, `enable_thinking: false`, tarif `0` USD déclaré) et initialise le compte budgétaire global `0` USD + le profil chat par défaut.
  - **Dérogation documentaire explicite `ARB-1` (mode autonome UI — Mandat 88 §2D, Option A)** : dans `overlays/homelab-{dev,qa}-airgap/provider-nemotron.json`, l'accès direct d'`unleashd` vers `https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1` (mTLS TLS 1.3 strict via `/run/unleashd/llm-tls/`, **`0` egress Internet**) constitue une **dérogation documentée réservée exclusivement à l'instance autonome UI `unleash-airgap`**. Elle découle du fait qu'Unleash autonome reste sans dépendance obligatoire à AIFM (`ADR-25`), qu'`ovpt-aifm` `engine-v1` n'expose pas de route OpenAI `/v1/chat/completions` et que le namespace `unleash-airgap` ne détient aucun secret mTLS AIFM (`ovtp-ops` y provisionne explicitement `Secret/ovtp-local-llm-client-tls` et TCP `8443` dans `NetworkPolicy/ovtp-airgap-baseline`). L'identité mTLS reste strictement confinée à `unleashd` (jamais montée dans `unleash-web`, ni exposée au navigateur ou aux workers). Les **workers éphémères** (`worker-v2` → `C12` `POST /internal/v1/worker-missions/llm-relay`) et les **ateliers persistants confinés** (`UNLEASH_C14_RELAY_URL`) demeurent intégralement soumis à `ARB-1` (relais `C14`) et au modèle Worker Zero-Secret.
  - `UNLEASH_C14_RELAY_URL=https://engine-v1.ovpt-aifm-airgap.svc.cluster.local:8447` documente et expose le relais souverain Stack 2 pour les ateliers persistants confinés (`ARB-1`).

Déploiement et qualification :

```bash
source ~/homelab-k8s/env.sh
kubectl --context dev apply --dry-run=server -k deploy/k8s/overlays/homelab-dev-airgap
kubectl --context dev apply -k deploy/k8s/overlays/homelab-dev-airgap
kubectl --context dev -n unleash-airgap rollout status deploy/unleash --timeout=240s
python3 -B tools/e2e/verify_k8s_unleash_airgap.py --env dev --expected-digest sha256:<digest-oci-index>

# QA (même digest OCI immuable, zéro secret de tirage privé)
kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/homelab-qa-airgap
kubectl --context qa apply -k deploy/k8s/overlays/homelab-qa-airgap
kubectl --context qa -n unleash-airgap rollout status deploy/unleash --timeout=240s
python3 -B tools/e2e/verify_k8s_unleash_airgap.py --env qa --compare-dev --expected-digest sha256:<digest-oci-index>
```

## 8. Démo Publique QA (`*.{cloud,airgap}.demo.ovpt.ai`, Mandat 173)

Deux overlays Kustomize **additifs** préparent l'exposition publique QA derrière Caddy VPS (`demo-gate` + tunnel `frpc` → `traefik-demo:9443` `demo-websecure`) et le Keycloak démo isolé (`ovtp-demo-identity`, `https://sso.demo.ovpt.ai/realms/unleash`) sans jamais altérer DEV ni les ressources LAN internes :

| Stack | Namespace QA | Overlay Kustomize | Hôte Démo Public (`entryPoints: [websecure, demo-websecure]`) | Certificat (`homelab-ca`) | Identité consommée |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Cloud** | `unleash` | [`overlays/qa-demo`](overlays/qa-demo/kustomization.yaml) *(hérite de `../qa`)* | `unleash.cloud.demo.ovpt.ai` | `Certificate/unleash-web-demo-tls` | `ConfigMap/ovtp-demo-identity-config` + `Secret/ovtp-demo-identity-oidc-secret` |
| **Airgap B2B** | `unleash-airgap` | [`overlays/homelab-qa-airgap-demo`](overlays/homelab-qa-airgap-demo/kustomization.yaml) *(hérite de `../homelab-qa-airgap`)* | `unleash.airgap.demo.ovpt.ai` | `Certificate/unleash-web-demo-tls` | `ConfigMap/ovtp-demo-identity-config` + `Secret/ovtp-demo-identity-oidc-secret` |

Invariants garantis :

- **Zéro impact LAN / DEV** : `IngressRoute/unleash-web` (`unleash.qa.k8s.home.arpa` et `unleash-airgap.qa.k8s.home.arpa`) reste intact sur `entryPoints: [websecure]` uniquement (jamais `demo-websecure`), `ConfigMap/ovtp-identity-config` et `Secret/ovtp-identity-oidc-secret` ne sont ni modifiés ni supprimés, et le digest immuable `@sha256:…` est hérité à l'identique sans `imagePullSecrets`.
- **Cookies & `demo-gate` (`ovpt_demo_session`)** : `unleash-web` pose `__Host-unleash_session` (`HttpOnly; Secure; SameSite=Strict; Path=/`) et `__Host-unleash_oidc_tx` (`HttpOnly; Secure; SameSite=Lax; Path=/`) sans collision avec `ovpt_demo_session` (`Domain=.demo.ovpt.ai`). Le middleware additif `Middleware/unleash-web-demo-headers` retire l'en-tête de réponse `Clear-Site-Data` sur la seule route démo afin d'empêcher `POST /api/v1/auth/logout` de purger le cookie `ovpt_demo_session` du portail démo tout en conservant la révocation serveur et l'effacement `Max-Age=0` de `__Host-unleash_session`.
- **Rôles & isolation inter-entreprises (`AUD-P5-UNLEASH-002`)** : `allowed_roles = ["unleash-operator", "unleash-viewer"]` (comptes `user1`/`user2` en lecture/écriture, `user3..user10` cantonnés en lecture seule `read_only=true`) et `workspace_claim_paths = ["affectation"]` (`Direction-A`/`RH-A` vs `Direction-B`/`RH-B`, 100 % disjoints entre entreprises A..E). Les 3 sondes HTTP `unleash-web` (`startupProbe`, `readinessProbe`, `livenessProbe`) envoient l'en-tête `Host` démo exact (protection anti-DNS-rebinding).
- **Prérequis Airgap côté plateforme** : en mode Airgap (`unleash-airgap`), la résolution de `sso.demo.ovpt.ai` vers CoreDNS → Traefik in-cluster (zéro egress Internet) exige l'autorisation DNS L7 exacte `matchName: "sso.demo.ovpt.ai"` dans `CiliumClusterwideNetworkPolicy/ovtp-airgap-dns-l7`.

Validation serveur sans mutation (Phase 1) puis bascule contrôlée (Phase 2) :

```bash
source ~/homelab-k8s/env.sh

# Phase 1 : validation serveur uniquement (0 mutation QA)
kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa-demo
kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/homelab-qa-airgap-demo

# Phase 2 : bascule live QA Démo Publique (après feu vert cutover)
kubectl --context qa apply -k deploy/k8s/overlays/qa-demo
kubectl --context qa -n unleash wait --for=condition=Ready certificate/unleash-web-demo-tls --timeout=120s
kubectl --context qa -n unleash rollout status deploy/unleash --timeout=240s

kubectl --context qa apply -k deploy/k8s/overlays/homelab-qa-airgap-demo
kubectl --context qa -n unleash-airgap wait --for=condition=Ready certificate/unleash-web-demo-tls --timeout=120s
kubectl --context qa -n unleash-airgap rollout status deploy/unleash --timeout=240s

# Retour arrière immédiat vers les overlays QA LAN internes
kubectl --context qa apply -k deploy/k8s/overlays/qa
kubectl --context qa apply -k deploy/k8s/overlays/homelab-qa-airgap
```

## 9. Gestion centralisée des secrets OpenBao + ESO (`deploy/k8s/eso/`)

La gestion déclarative des secrets applicatifs repose sur **OpenBao** (namespace socle `ovtp-secrets`, vague `v2`) et **External Secrets Operator (`external-secrets.io/v1`)**, dans le strict respect du cloisonnement par environnement (`dev` ≠ `qa`), par stack (`cloud` ≠ `airgap`), par conteneur (`unleash-web` ≠ `unleashd`) et avec **zéro `ClusterRole`, `ClusterRoleBinding` ou `ClusterSecretStore`** (`automountServiceAccountToken: false`).

### Architecture `SecretStore` & isolement

- **`SecretStore/openbao-unleash`** (un par namespace : `unleash` en Cloud, `unleash-airgap` en Airgap) :
  - Endpoint interne TLS strict : `https://openbao.ovtp-secrets.svc.cluster.local:8200` (`path: secret`, `version: v2`).
  - Vérification TLS stricte via `caProvider` (`ConfigMap/ovtp-identity-config`, clé `ca.crt`, validation complète de la chaîne CA du cluster).
  - Authentification Kubernetes dédiée par namespace : `mountPath: kubernetes`, `serviceAccountRef: eso-unleash-auth` (pré-provisionné par `ovtp-ops`), rôle `eso-unleash-cloud` (`unleash`) ou `eso-unleash-airgap` (`unleash-airgap`).

### Phase 1 — Miroirs Staging sans impact (actifs sur DEV & QA)

Les bundles Phase 1 restent strictement non intrusifs vis-à-vis des overlays existants (`deploy/k8s/overlays/*` inchangés, zéro redémarrage de pod) et synchronisent les miroirs `*-eso-staging` (`creationPolicy: Owner`, `deletionPolicy: Retain`, `refreshInterval: 15s`) :

| Cible | Kustomization Phase 1 | Chemins OpenBao KV v2 synchronisés |
| :--- | :--- | :--- |
| **DEV Cloud** (`unleash`) | [`eso/staging/dev/cloud`](eso/staging/dev/cloud/kustomization.yaml) | `ovpt/dev/unleash/cloud/{oidc,dam-bridge}` |
| **DEV Airgap** (`unleash-airgap`) | [`eso/staging/dev/airgap`](eso/staging/dev/airgap/kustomization.yaml) | `ovpt/dev/unleash/airgap/{oidc,dam-bridge,local-llm-tls}` |
| **QA Cloud** (`unleash`) | [`eso/staging/qa/cloud`](eso/staging/qa/cloud/kustomization.yaml) | `ovpt/qa/unleash/cloud/{oidc,dam-bridge}` |
| **QA Airgap** (`unleash-airgap`) | [`eso/staging/qa/airgap`](eso/staging/qa/airgap/kustomization.yaml) | `ovpt/qa/unleash/airgap/{oidc,dam-bridge,local-llm-tls}` |

### Phase 2 — Bundles Cutover & Hot-Reload sans coupure (prêts-à-appliquer)

Les bundles Phase 2 incluent chaque overlay de base sans le modifier, déclarent les `ExternalSecret` sur les secrets finaux (`creationPolicy: Merge` pour adoption sans coupure, puis transition documentée vers `Owner` en conservant `deletionPolicy: Retain`, `refreshInterval: 30s`) et appliquent `patch-deployment-hot-reload.yaml` :

- **DEV** : [`eso/cutover/dev/cloud`](eso/cutover/dev/cloud/kustomization.yaml) · [`eso/cutover/dev/airgap`](eso/cutover/dev/airgap/kustomization.yaml)
- **QA** : [`eso/cutover/qa/cloud`](eso/cutover/qa/cloud/kustomization.yaml) · [`eso/cutover/qa/airgap`](eso/cutover/qa/airgap/kustomization.yaml)
- **Rechargement à chaud (`<= 60 s`, compatible `..data`)** : `patch-deployment-hot-reload.yaml` retire les `initContainers` de copie tmpfs figée et monte directement en lecture seule (`defaultMode: 288` = `0440`, sans `subPath`) :
  - dans **`unleash-web`** uniquement : `Secret/ovtp-identity-oidc-secret` sur `/run/secrets/oidc` + `OIDC_CLIENT_SECRET_FILE=/run/secrets/oidc/OIDC_CLIENT_SECRET` (jamais d'accès à `unleash-dam-bridge` ni `ovtp-local-llm-client-tls`) ;
  - dans **`unleashd`** uniquement : `Secret/unleash-dam-bridge` sur `/run/unleashd/dam-bridge` (`signing.key`, `dam-response.pub`, mTLS) et, en Airgap uniquement, `Secret/ovtp-local-llm-client-tls` sur `/run/unleashd/llm-tls` (jamais d'accès à `ovtp-identity-oidc-secret`).
- **Invariant Airgap `ARB-2` (strict)** : le manifest opt-in Cloud [`eso/cutover/dev/cloud/externalsecret-llm-providers.yaml`](eso/cutover/dev/cloud/externalsecret-llm-providers.yaml) / [`eso/cutover/qa/cloud/externalsecret-llm-providers.yaml`](eso/cutover/qa/cloud/externalsecret-llm-providers.yaml) (`ovpt/<env>/unleash/cloud/llm-providers` → `Secret/unleash-llm-providers`) existe **exclusivement en Cloud**. Aucune clé ni référence fournisseur LLM cloud n'existe dans `unleash-airgap` (seul `ovtp-local-llm-client-tls` mTLS y est autorisé).
- **OpenBao Transit KMS (optionnel)** : le socle `ovtp-ops` pré-provisionne par environnement la clé Transit `<env>-unleash-kek` (`dev-unleash-kek`, `qa-unleash-kek`), les rôles `transit-unleash-cloud` / `transit-unleash-airgap` liés à `ServiceAccount/unleash` ainsi que l'egress ciblé TCP `8200` (`NetworkPolicy/allow-unleash-to-openbao` + `CiliumNetworkPolicy/openbao-transit-v2-netpol`). L'activation côté `unleashd` reste opt-in et sans impact en Phase 1.

### Validation `--dry-run=server` et tests offline

```bash
# Contrôle offline complet des 8 cibles + invariant ARB-2 + confinement hot-reload
python3 -B -m unittest discover -v -s tools -p "test_eso_manifests.py"

# Validation serveur sans écriture (Phase 1 staging & Phase 2 cutover)
source ~/homelab-k8s/env.sh && \
  kubectl --context dev apply --dry-run=server -k deploy/k8s/eso/staging/dev/cloud && \
  kubectl --context dev apply --dry-run=server -k deploy/k8s/eso/staging/dev/airgap && \
  kubectl --context dev apply --dry-run=server -k deploy/k8s/eso/cutover/dev/cloud && \
  kubectl --context dev apply --dry-run=server -k deploy/k8s/eso/cutover/dev/airgap && \
  kubectl --context qa apply --dry-run=server -k deploy/k8s/eso/staging/qa/cloud && \
  kubectl --context qa apply --dry-run=server -k deploy/k8s/eso/staging/qa/airgap && \
  kubectl --context qa apply --dry-run=server -k deploy/k8s/eso/cutover/qa/cloud && \
  kubectl --context qa apply --dry-run=server -k deploy/k8s/eso/cutover/qa/airgap
```
