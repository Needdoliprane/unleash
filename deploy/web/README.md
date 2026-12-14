# Guide opérateur — Interface Web distante `unleash-web` (`ADR-27`)

Ce répertoire regroupe les modèles opérationnels pour exposer l'interface Web distante opt-in **`unleash-web`** (`unleash web serve`) devant une instance persistante H24 d'`unleashd` (`INV-032` : une autorité, un ledger SQLite, socket Unix privé `0600`, aucun port TCP ouvert dans `unleashd`).

| Fichier | Rôle |
|---|---|
| [`unleash-web.example.toml`](unleash-web.example.toml) | Configuration TOML complète (`[web]`, `[web.tls]` optionnel, profils `oidc`, `password`, `one_time_code`, `trusted_proxy`). |
| [`nginx-unleash-web.conf`](nginx-unleash-web.conf) | Reverse proxy Nginx durci (TLS 1.3/1.2, HSTS, anti-spoofing, limite `1m`, location SSE `/api/v1/events` sans buffering). |
| [`haproxy-unleash-web.cfg`](haproxy-unleash-web.cfg) | Reverse proxy HAProxy durci (TLS 1.3/1.2, HSTS, anti-spoofing, backend standard + backend SSE dédié `be_unleash_web_sse`). |
| [`ai-guard-ingress-unleash-web.yaml`](ai-guard-ingress-unleash-web.yaml) | Manifeste Kubernetes aligné sur les conventions réelles d'`AI-Guard` (Pod Security `restricted` `v1.36`, `NetworkPolicy` ingress-only sur `7432`, secrets montés en lecture seule `defaultMode: 256` / projection K8s `0440`, sondes `/api/v1/auth/status`, Ingress SSE sans buffering). |

> **Principe fail-closed :** aucun secret ne doit être committé dans Git, intégré dans une image conteneur ou transmis en argument de ligne de commande. Hors loopback, `unleash-web` impose HTTPS (TLS natif ou `X-Forwarded-Proto: https` depuis `trusted_proxies`) et refuse les cookies de session en clair.

---

## 0. Démarrage Day-0 local en 3 commandes (sans Docker, sans IdP)

Pour démarrer Unleash de zéro sur un poste local (daemon SQLite sur socket Unix `0600` + interface Web locale en boucle `127.0.0.1:7432`, zéro port TCP ouvert dans `unleashd`, zéro secret en clair) :

```sh
# 1. Amorcer une base locale de démonstration déterministe (projets, workflow v1.1, profils locaux)
unleash dev seed --data-root "$HOME/unleash-local"

# 2. Démarrer le daemon durable (terminal 1 — socket Unix privé 0600 uniquement, INV-032)
unleashd --data-root "$HOME/unleash-local" --foreground --ready-json

# 3. Exposer le renderer Web en boucle locale (terminal 2 — ouvrir le lien #unleash_launch= affiché sur stderr ou utiliser --launch-token-file 0600)
unleash web serve --listen 127.0.0.1:7432 --auth-mode none --launch-token-file "$HOME/unleash-local/unleash-web.launch-token" --dist-dir apps/gui-renderer/dist
```

> Sous Linux sans répertoire runtime utilisateur (`/run/user/<uid>`), passer `--rendezvous-dir "$HOME/.unleash-rdv"` (`chmod 0700`) à `unleash dev seed`, `unleashd` et `unleash --socket "$HOME/.unleash-rdv/daemon.sock" web serve`. Sur poste macOS de développement (dépôt SMB), charger d'abord `source tools/bench/env.sh`.

---

## 1. Profils d'authentification et démarrage

Copier d'abord le modèle hors du dépôt :

```sh
install -d -m 0750 /etc/unleash-web
install -d -m 0700 /run/secrets/unleash-web
cp deploy/web/unleash-web.example.toml /etc/unleash-web/unleash-web.toml
```

### 1.1 Mode local (`local -> none`, défaut sur poste local)

Destiné uniquement à une consultation locale par le même compte (UID) que `unleashd`. `listen_addr` doit être une adresse loopback (`127.0.0.1` ou `::1`) ; toute adresse non-loopback avec `auth_mode = "none"` est refusée au démarrage. Un jeton de lancement aléatoire 256 bits est généré au démarrage (écrit en mode `0600` via `--launch-token-file` ou affiché une seule fois sur `stderr` sous forme `…/#unleash_launch=<jeton>`) : un autre UID local ou un conteneur en réseau hôte ne peut pas ouvrir de session (`OPUS-024`).

```toml
[web]
listen_addr = "127.0.0.1:7432"
dist_dir = "apps/gui-renderer/dist"
auth_mode = "none"
```

```sh
unleash web serve --config /etc/unleash-web/unleash-web.toml
```

### 1.2 Mode `one_time_code` (code unique haute entropie)

Adapté à un accès distant ponctuel ou à un tunnel sans IdP. Au démarrage, `unleash-web` génère un code cryptographique aléatoire (`>= 128 bits` d'entropie), affiché une seule fois sur la sortie opérateur (ou écrit dans un fichier `0600`), stocké uniquement haché en mémoire, valable `code_ttl_secs` (défaut `300 s`) et invalidé dès le premier échange contre un cookie de session (`single_use = true`).

```toml
[web]
listen_addr = "127.0.0.1:7432"
public_origin = "https://unleash.example.com"
auth_mode = "one_time_code"
trusted_proxies = ["127.0.0.1/32", "::1/128"]

[web.auth.one_time_code]
code_ttl_secs = 300
single_use = true
```

### 1.3 Mode `password` (Argon2id en fichier `0600` / `0400`)

Générer le hash **Argon2id** au format PHC (`$argon2id$...`) directement dans un fichier privé `0600` sans exposer le mot de passe dans l'historique shell ni dans `ps` :

```sh
(
  umask 077
  set -C
  trap 'stty echo' EXIT INT TERM
  stty -echo
  printf 'Mot de passe opérateur unleash-web : ' >&2
  IFS= read -r pw
  stty echo
  printf '\n' >&2
  # Avec l'outil CLI `argon2` (paquet `argon2`, paramètres OWASP Argon2id : m=64 MiB, t=3, p=1)
  printf '%s' "$pw" | argon2 "$(openssl rand -base64 16)" -id -t 3 -m 16 -p 1 -l 32 -e \
    > /run/secrets/unleash-web/unleash_web_argon2.hash
  unset pw
)
chmod 0600 /run/secrets/unleash-web/unleash_web_argon2.hash
```

Puis dans `/etc/unleash-web/unleash-web.toml` :

```toml
[web]
listen_addr = "127.0.0.1:7432"
public_origin = "https://unleash.example.com"
auth_mode = "password"
trusted_proxies = ["127.0.0.1/32", "::1/128"]

[web.auth.password]
username = "admin"
password_hash_file = "/run/secrets/unleash-web/unleash_web_argon2.hash"
```

### 1.4 Mode `oidc` (SSO Keycloak — Authorization Code + PKCE S256)

`unleash-web` agit en **BFF (Backend-for-Frontend)** : les jetons `access_token`, `id_token` et `refresh_token` ne quittent jamais le processus Rust et ne sont jamais stockés dans `localStorage`/`sessionStorage`. Le navigateur ne reçoit qu'un cookie de session opaque `HttpOnly; Secure; SameSite=Strict`.

#### Configuration recommandée du client Keycloak `unleash-web` (Keycloak 26.8.1+, aligné sur `AI-Guard`)

1. **Issuer strict et cohérent** : l'URL `issuer_url` (ex. `https://sso.example.com/realms/ovpt`) doit être strictement identique pour le navigateur et pour `unleash-web` (`KC_HOSTNAME_STRICT=true` côté Keycloak). Ne jamais substituer par `localhost`, un nom de service interne ou une IP.
2. **Création du client `unleash-web`** (protocole `openid-connect`) :
   - **Standard flow** (Authorization Code) : **activé** (`standardFlowEnabled: true`).
   - **PKCE Code Challenge Method** : **`S256` obligatoire** (`pkce.code.challenge.method: S256`).
   - **Flux désactivés** : Implicit flow (`false`), Direct access grants / mot de passe (`false`), Service accounts (`false`), OAuth 2.0 Device Authorization Grant (`false`), CIBA (`false`), Token Exchange (`false`).
   - **Type de client** :
     - *Confidentiel* : activer Client authentication et placer le secret dans `/run/secrets/unleash-web/unleash_oidc_client_secret` (`0600` hôte / `0400` conteneur).
     - *Public PKCE pur* (convention Web d'`AI-Guard`) : désactiver Client authentication et omettre `client_secret_file` dans `unleash-web.toml`.
   - **Valid redirect URIs** (exacte, **aucun joker `*`**) :
     `https://unleash.example.com/api/v1/auth/oidc/callback`
   - **Web origins** (exacte) :
     `https://unleash.example.com`
   - **Valid post logout redirect URIs** (exacte, **sans `+` ni joker** ; en export JSON brut Keycloak 26.8.1, le séparateur multivaleur de l'attribut `post.logout.redirect.uris` est `##`) :
     `https://unleash.example.com/`
3. **Client scopes par défaut** : conserver **`basic`** (fournit le claim obligatoire `sub` via `oidc-sub-mapper`), **`profile`** et **`email`**.
4. **Rôle et mapper `unleash-operator`** :
   - Désactiver **Full scope allowed** (`fullScopeAllowed: false`) afin de ne projeter que les rôles explicitement autorisés.
   - Créer le rôle **`unleash-operator`** (rôle client `unleash-web` ou rôle de realm dédié) et l'attribuer uniquement aux opérateurs autorisés.
   - Ajouter un **Protocol Mapper** (`oidc-usermodel-client-role-mapper` ou `oidc-usermodel-realm-role-mapper`) sur le client `unleash-web` :
     - **Token Claim Name** : `roles` (ou `resource_access.unleash-web.roles`)
     - **Claim JSON Type** : `String`, **Multivalued** : `true`
     - **Add to ID token** : `true` et **Add to access token** : `true`
   - Configurer `allowed_roles = ["unleash-operator"]` dans `[web.auth.oidc]` (obligatoire : une liste vide est refusée au démarrage ; optionnellement `allowed_subjects` pour une liste blanche stricte de `sub`/e-mails).
5. **PKI interne** : si Keycloak utilise une autorité de certification privée, renseigner `ca_cert_file = "/etc/unleash-web/pki/idp-ca.pem"` avec **la seule chaîne publique d'AC** (jamais de clé privée d'AC, jamais de désactivation TLS).
6. **Essai isolé local** : le dépôt `AI-Guard` fournit une pile de démonstration Keycloak 26.8.1 (`deploy/keycloak-demo/`). Ses comptes et son realm de démo sont strictement réservés aux tests locaux isolés et ne doivent jamais être importés en production.

### 1.5 Mode `trusted_proxy` (authentification déléguée au frontal)

À utiliser uniquement lorsque le reverse proxy frontal authentifie l'utilisateur (ex. mTLS client, `oauth2-proxy`, SSO proxy d'entreprise) et injecte des en-têtes vérifiés après avoir **supprimé** ceux venus du client :

```toml
[web]
listen_addr = "127.0.0.1:7432"
public_origin = "https://unleash.example.com"
auth_mode = "trusted_proxy"
trusted_proxies = ["127.0.0.1/32", "::1/128"]

[web.auth.trusted_proxy]
user_header = "X-Forwarded-User"
groups_header = "X-Forwarded-Groups"
required_group = "unleash-operator"
```

### 1.6 Mode `none` distant (opt-in explicite — avertissement)

> **Avertissement de sécurité :** n'activez `auth_mode = "none"` avec `allow_unauthenticated_remote = true` **que** derrière un tunnel privé chiffré et authentifié (WireGuard, Tailscale, tunnel SSH, VPN d'entreprise) dont vous maîtrisez l'intégralité des pairs. L'interface affiche un bandeau d'avertissement permanent et l'option `allow_web_secret_write_only` reste interdite hors HTTPS + authentification forte (`oidc` ou `password`).

---

## 2. Déploiement derrière Nginx, HAProxy ou AI-Guard Ingress

### 2.1 Nginx

1. Copier `deploy/web/nginx-unleash-web.conf` vers `/etc/nginx/conf.d/unleash-web.conf`.
2. Remplacer `unleash.example.com`, les chemins de certificats TLS (`ssl_certificate` / `ssl_certificate_key`) et, si besoin, l'adresse amont dans `upstream unleash_web_backend`.
3. Vérifier la syntaxe et recharger :

```sh
nginx -t
systemctl reload nginx
```

Le bloc exact `location = /api/v1/events` désactive explicitement `proxy_buffering`, `proxy_cache`, `chunked_transfer_encoding` et `gzip`, fixe `proxy_read_timeout 3600s` et répète l'ensemble des directives `proxy_set_header` (car Nginx n'hérite pas des `proxy_set_header` du bloc `server` dès qu'une directive `proxy_set_header` est présente dans un `location`).

### 2.2 HAProxy

1. Copier `deploy/web/haproxy-unleash-web.cfg` vers `/etc/haproxy/haproxy-unleash-web.cfg`.
2. Provisionner `/etc/haproxy/certs/unleash-web.pem` (`0600`, chaîne complète + clé privée) et adapter `unleash.example.com`.
3. Vérifier la syntaxe et recharger :

```sh
haproxy -c -f /etc/haproxy/haproxy-unleash-web.cfg
systemctl reload haproxy
```

L'ACL `acl is_sse path /api/v1/events` oriente le flux SSE vers `be_unleash_web_sse` (`no option http-buffer-request`, `timeout tunnel 1h`, `timeout server 1h`, sans compression sur `text/event-stream`).

### 2.3 Kubernetes & AI-Guard Ingress

Points d'alignement avec le confinement `AI-Guard` :

- Le manifeste déploie la sandbox persistante (`unleashd` + `unleash-web`) dans son propre namespace `ai-guard-unleash-web` (`Pod Security: restricted` épinglé à `v1.36`), distinct de `ai-guard-control` (`pods: 0`) et des namespaces workers `ai-guard-tenant-*` (dont `ai-guard-default-deny` et l'absence d'egress ne sont jamais modifiés).
- Le relais HTTP interne `agentsandbox ingress` d'AI-Guard limite les corps à `256 Kio` et les lectures à `5 s` ; `unleash-web` passe donc par son propre objet `Ingress` (`1m` + SSE non bufferisé).
- Les images doivent être épinglées par digest `@sha256:...` avant déploiement.

Provisionnement du namespace, des Secrets hors bande (jamais dans le dépôt) et application :

```sh
# 1. Créer d'abord le namespace `ai-guard-unleash-web` avec Pod Security `restricted` v1.36
kubectl create namespace ai-guard-unleash-web
kubectl label namespace ai-guard-unleash-web \
  app.kubernetes.io/part-of=ai-guard \
  app.kubernetes.io/name=unleash-web \
  app.kubernetes.io/component=remote-web-ui \
  pod-security.kubernetes.io/enforce=restricted \
  pod-security.kubernetes.io/enforce-version=v1.36 \
  pod-security.kubernetes.io/audit=restricted \
  pod-security.kubernetes.io/audit-version=v1.36 \
  pod-security.kubernetes.io/warn=restricted \
  pod-security.kubernetes.io/warn-version=v1.36

# 2. Créer le Secret d'auth hors dépôt (`defaultMode: 256` ; 0440 sur projection `..data/` avec `fsGroup: 1000`)
kubectl create secret generic unleash-web-auth-secrets \
  --namespace ai-guard-unleash-web \
  --from-file=unleash_oidc_client_secret=/chemin/prive/unleash_oidc_client_secret \
  --from-file=unleash_web_argon2.hash=/chemin/prive/unleash_web_argon2.hash

# 3. Créer le Secret TLS du frontal (`unleash-web-tls`)
kubectl create secret tls unleash-web-tls \
  --namespace ai-guard-unleash-web \
  --cert=/chemin/prive/fullchain.pem \
  --key=/chemin/prive/privkey.pem

# 4. Adapter les digests d'images, le domaine, `trusted_proxies` (et décommenter la
#    NetworkPolicy Egress OIDC si `auth_mode = "oidc"`), puis appliquer
kubectl apply -f deploy/web/ai-guard-ingress-unleash-web.yaml
```

> **Important :** la présence des objets `NetworkPolicy` ne prouve pas leur application effective par le plugin CNI du cluster ; valider l'enforcement CNI séparément avant mise en production. Pour `ingress-nginx`, activer HSTS (`hsts`, `hsts-max-age`, `hsts-include-subdomains`) et exclure `text/event-stream` de `gzip-types` dans le `ConfigMap` global `ingress-nginx-controller` (ces paramètres ne sont pas des annotations par objet `Ingress`). Sur les clusters où `allow-snippet-annotations` est désactivé (recommandé), configurer le ConfigMap `proxy-set-headers` du contrôleur Ingress pour vider `X-Forwarded-User` et `X-Forwarded-Groups` en amont.

---

## 3. Checklist de vérification post-déploiement

Exécuter ces contrôles après chaque mise en service ou modification du frontal :

1. **Redirection HTTP -> HTTPS et TLS** :
   ```sh
   curl -sSI http://unleash.example.com/ | grep -iE '^(HTTP/|location:)'
   # Attendu : HTTP/1.1 301 ... et Location: https://unleash.example.com/
   ```
2. **En-têtes de sécurité (sans duplication ni affaiblissement de la CSP)** :
   ```sh
   curl -sSI https://unleash.example.com/api/v1/auth/status
   ```
   Vérifier la présence exacte (une seule occurrence chacune) de :
   - `Strict-Transport-Security: max-age=31536000; includeSubDomains`
   - `Content-Security-Policy` stricte émise par `unleash-web` (`default-src 'self'; ...; frame-ancestors 'none'; object-src 'none'; form-action 'self'`)
   - `X-Content-Type-Options: nosniff`
   - `Referrer-Policy: no-referrer`
   - `Cross-Origin-Opener-Policy: same-origin`
   - Absence d'en-tête `X-Powered-By` ou de numéro de version dans `Server`.
3. **Flux SSE non bufferisé (`/api/v1/events`)** :
   ```sh
   # Avec un cookie de session authentifié valide et le jeton CSRF issu de /api/v1/auth/status
   # (jamais de token en query string)
   curl -sS -N -D - -b /chemin/prive/cookie.jar \
     -H 'Origin: https://unleash.example.com' \
     -H 'X-Unleash-CSRF: <csrf_token>' \
     'https://unleash.example.com/api/v1/events?batch_limit=10'
   ```
   Vérifier :
   - En-têtes de réponse : `Content-Type: text/event-stream; charset=utf-8`, `Cache-Control: no-cache, no-transform`, `X-Accel-Buffering: no`.
   - Réception immédiate du premier événement (`snapshot_loaded`) puis d'un heartbeat `: keepalive` toutes les ~15 s sans attendre la fermeture de connexion ni un remplissage de tampon.
4. **Test anti-spoofing `X-Forwarded-User` / `X-Forwarded-Groups`** :
   ```sh
   curl -sS -H 'X-Forwarded-User: admin' -H 'X-Forwarded-Groups: unleash-operator' \
     https://unleash.example.com/api/v1/auth/status
   ```
   Attendu : `"authenticated": false` (le frontal a supprimé les en-têtes forgés avant de transmettre à `unleash-web`). En accès direct depuis une IP absente de `trusted_proxies`, `unleash-web` doit également ignorer/refuser ces en-têtes.
5. **Plafond de payload (`1 MiB`) et opérations interdites** :
   - Un `POST` > 1 MiB est refusé en `413 Payload Too Large`.
   - Les opérations `Hello`, `RecordClaim`, `RecordObservation` et `RecordJudgment` renvoient `403` / `404`.
6. **Secrets et limites connues** :
   - Permissions vérifiées (`0600` sur hôte, `0400` en conteneur ou `0440` projection Kubernetes `..data/` sans bit world), aucun secret dans les journaux `unleash-web` / frontal.
   - `allow_web_secret_write_only = false` par défaut (les secrets fournisseurs restent provisionnés côté sandbox/CLI/AI-Guard).
   - `navigator.clipboard.writeText` requiert un contexte sécurisé (HTTPS ou `localhost`) ; les flux OAuth loopback `127.0.0.1` des connecteurs Drive/OneDrive demeurent réservés à l'usage local.

---

## 4. Intégration Keycloak 26.8.2 mutualisé (`ovtp-ops`) et stack locale E2E

Pour raccorder localement `unleash-web` au Keycloak 26.8.2 mutualisé (`/Volumes/personal_folder/ovtp-ops`, realm dédié `unleash`, issuer strict `https://sso.ovpt.test:18440/realms/unleash`), le dépôt fournit une stack Docker Compose reproductible sans aucun montage bind SMB et sans aucun secret dans Git :

| Fichier | Rôle |
|---|---|
| `deploy/web/unleash-web.ovtp-ops.example.toml` | Configuration `unleash-web` OIDC PKCE S256 pointant sur `https://sso.ovpt.test:18440/realms/unleash`, CA publique `/etc/ovtp-identity/ca.crt`, secret confiné `0400`, `allowed_roles = ["unleash-operator"]` |
| `deploy/web/nginx-ovtp-ops.conf` | Frontal Nginx TLS durci (`https://unleash.ovpt.localhost:17432`), anti-spoofing `X-Forwarded-User/Groups`, SSE `/api/v1/events` non bufferisé, HSTS unique |
| `deploy/web/compose.ovtp-ops.yaml` | Stack 3 services : `unleashd` (`network_mode: none`, socket Unix `0600`, zéro TCP `INV-032`), `unleash-web` (`unleash_internal` + réseau externe `ovtp-identity` + volume `ovtp_ops_public_ca:ro`), `unleash-proxy` (`127.0.0.1:17432`) |
| `tools/e2e/stage_ovtp_ops_stack.py` | Construit `ovpt/unleash-runtime:local` depuis `deploy/k8s/Dockerfile` (Debian 13 Trixie slim durci, zéro `nativegui`/`webkit2gtk`, option `--build-mode bench` disponible sur la même base Trixie épinglée), peuple les volumes POSIX (`0400`/`0700`) depuis `ovtp-ops/.state/clients/unleash/unleash_oidc_client_secret` (jamais copié dans le dépôt), valide `nginx -t` |
| `tools/e2e/run_ovtp_ops_e2e.py` | Campagne E2E live `E2E-01`..`E2E-09` (OIDC PKCE S256, RBAC négatif `unleash-viewer`, isolation inter-realm `aifm`, CA invalide fail-closed, durcissement HTTP, `CreateProject`/SSE/quota 429, logout réel Keycloak, zéro fuite logs) |
| `tools/e2e/run_business_and_modes_e2e.py` | Campagne E2E live `E2E-10`..`E2E-13` (CLI UDS `0600`, `unleash dev seed`, workflow v1.1 draft/validate/publish, `Last-Event-ID`, isolation JWKS multi-realm, modes `none` distant fail-closed / `one_time_code` / `password` Argon2id) |

### Mise en service et exécution

```sh
# 0. Vérifier le socle mutualisé ovtp-ops (attendu : 10/10 PASS)
python3 /Volumes/personal_folder/ovtp-ops/scripts/verify.py

# 1. Préparer l'image locale et les volumes POSIX (hors Git, permissions 0400/0700)
python3 -B tools/e2e/stage_ovtp_ops_stack.py --export-proxy-cert /tmp/unleash-e2e-certs/proxy.crt

# 2. Démarrer la stack complète (unleashd + unleash-web + unleash-proxy)
docker compose -f deploy/web/compose.ovtp-ops.yaml up -d --force-recreate --wait

# 3. Exécuter les campagnes E2E complètes (zéro mock, UNLEASH_LIVE_TESTS=0)
python3 -B tools/e2e/run_ovtp_ops_e2e.py
python3 -B tools/e2e/run_business_and_modes_e2e.py

# 4. Arrêt propre (optionnel ; ne touche jamais ovtp-ops)
docker compose -f deploy/web/compose.ovtp-ops.yaml down
```

> **Accès depuis un navigateur interactif sur l'hôte macOS :** `unleash.ovpt.localhost` se résout nativement vers `127.0.0.1`, tandis que `sso.ovpt.test` nécessite une entrée opérateur `/etc/hosts` (`127.0.0.1 sso.ovpt.test`) et la confiance envers la CA publique `/Volumes/personal_folder/ovtp-ops/.state/public/ca.crt` (ainsi que le certificat local de `unleash-proxy` exporté dans `/tmp/unleash-e2e-certs/proxy.crt`). Les scripts E2E Python n'exigent aucune modification de `/etc/hosts` ni du magasin de certificats système.

---

## 5. Exploitation Day-2, diagnostic et reprise après incident

| Symptôme / besoin | Cause probable | Action opérateur recommandée |
| --- | --- | --- |
| `HTTP 403` sur `/api/v1/auth/oidc/callback` après connexion SSO | Compte authentifié dépourvu d'un rôle autorisé (`allowed_roles`, ex. `unleash-operator`) ou `allowed_subjects` | Attribuer le rôle client/realm `unleash-operator` dans Keycloak (le refus est volontairement fail-closed, zéro cookie émis) ; vérifier le mapper `roles` dans l'ID token et l'access token. |
| `HTTP 401` ou échec découverte OIDC au démarrage | `ca_cert_file` manquant/invalide pour une PKI privée, ou `issuer_url` différent entre navigateur et serveur | Vérifier que `ca_cert_file` contient la chaîne publique exacte de l'AC IdP (jamais de clé privée) et que `KC_HOSTNAME_STRICT=true` retourne un `issuer` identique à `issuer_url`. |
| `unleash-web` refuse de démarrer en mode `none` | Bind hors loopback (`0.0.0.0` ou IP non-loopback) sans opt-in explicite, ou en-têtes proxy distants non autorisés | Garder `listen_addr = "127.0.0.1:7432"` en local, ou passer en `oidc` / `password` / `one_time_code` pour tout accès distant. |
| UI locale bloquée sur *Lien de lancement requis* (`auth_mode = none`) | Onglet ouvert sans le fragment `#unleash_launch=…` ni cookie de session existant | Rouvrir le lien affiché par `make up` / `unleash web serve`, ou lire le fichier `0600` de `--launch-token-file` (`$(DATA_ROOT)/runtime/unleash-web.launch-token`). |
| Avertissements Nginx `an upstream response is buffered to a temporary file` | Tampons proxy par défaut (`32 KiB`) inférieurs à la taille des bundles JS ou snapshots JSON | Configurer `proxy_buffer_size 64k; proxy_buffers 16 64k;` sur `location /` tout en conservant strictement `proxy_buffering off;` sur `location = /api/v1/events`. |
| Redémarrage brutal d'`unleashd` ou d'`unleash-web` | Reprise après `SIGKILL` / maintenance conteneur | `unleashd` réconcilie automatiquement son journal SQLite et son socket Unix `0600` au redémarrage ; le navigateur reprend le flux SSE via `Last-Event-ID` sans perte d'état persisté. |
| Audit de non-fuite de secrets (`INV-052`) | Contrôle périodique Day-2 | Vérifier les journaux `unleashd`, `unleash-web` et reverse proxy : aucun secret fournisseur, `client_secret`, mot de passe, `code=` OAuth ou jeton `eyJ...` ne doit apparaître. |
