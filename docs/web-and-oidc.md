# Interface Web distante (`unleash-web`) & SSO OIDC Keycloak (`ADR-27`)

`unleash-web` (`unleash web serve`) sert exactement le même renderer React/TypeScript (`apps/gui-renderer/dist`) que l'application desktop, en se connectant uniquement au socket Unix local `0600` d'`unleashd` (qui n'ouvre **jamais** de port TCP).

## 1. Les 5 profils d'authentification

| Mode (`auth_mode`) | Usage | Garde-fous fail-closed |
| --- | --- | --- |
| **`none`** | Poste local (`127.0.0.1` uniquement, jeton de lancement 256 bits exigé) | Refusé hors loopback sauf opt-in `--allow-unauthenticated-remote` (VPN/tunnel privé) ; en loopback, frontière = même UID (`--launch-token-file` `0600` ou fragment `#unleash_launch=`) |
| **`one_time_code`** | Accès ponctuel sans annuaire | Code haute entropie (>= 128 bits), TTL court, usage unique |
| **`password`** | Équipe légère | Identifiant + hash PHC Argon2id dans fichier `0600`/`0400`, anti brute-force |
| **`oidc`** | SSO entreprise (Keycloak, IdP OIDC) | Authorization Code + PKCE `S256` côté serveur (BFF) : zéro jeton OIDC exposé au navigateur ; `allowed_roles` obligatoire (liste vide refusée au démarrage) |
| **`trusted_proxy`** | Proxy authentifiant frontal (mTLS / oauth2-proxy) | En-têtes acceptés uniquement depuis les CIDR listés dans `trusted_proxies` |

## 2. Protections réseau & navigateur

Avec `persistent_confined_ui`, le proxy AI-Guard transmet le nom affiché signé dans `x-aiguard-owner-display-name` en UTF-8 strict. Les autres en-têtes d’identité conservent leur décodage ASCII.

- **Périmètre Workspace Métier (`ovpt.workspaces.v1`, Mandat 55)** :
  - **Atelier persistant confiné (`persistent_confined_ui`)** : conserver `AIGUARD_WORKSPACE_ID` / `X-AIGuard-Workspace-Id` pour l'identifiant du conteneur Atelier, et configurer le workspace métier/données via `AIGUARD_DATA_WORKSPACE_ID` (ou `AIFM_DATA_WORKSPACE_ID`, UUID non-nil), `AIGUARD_DATA_WORKSPACE_SLUG`, `AIGUARD_DATA_WORKSPACE_LABEL` et `AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ`. Lorsqu'un `data_workspace_id` est verrouillé au démarrage, `unleash-web` vérifie la cohérence stricte avec l'en-tête signé `X-AIGuard-Data-Workspace-Id` (signature `aiguard.ui_proxy.identity.v2`) et renvoie **HTTP `403 Forbidden`** en mode fail-closed en cas d'absence ou d'écart.
  - **Mode Web autonome OIDC (`auth_mode = "oidc"`)** : le champ configurable `workspace_claim_paths` (défaut `["groups", "affectation"]`) permet de résoudre les workspaces autorisés d'un utilisateur directement depuis les claims Keycloak (y compris lorsque `groups` est absent et que seul `affectation` est renseigné), avec options de filtrage (`workspace_value_delimiter`, `workspace_prefix_filter`, `workspace_allow_patterns`, `workspace_deny_patterns`). Les requêtes ciblant un workspace non autorisé via `X-Unleash-Workspace` reçoivent **HTTP `403 Forbidden`** sans affecter le mode mono-utilisateur local (`none`).
  - **Affichage UI** : `GET /api/v1/auth/status` expose `data_workspace_scope` avec un libellé humain (jamais d'UUID brut à la place du nom). L'interface affiche le badge `Workspace : <nom>` avec infobulle explicite (`Confiné à ce workspace (+ Commun en lecture)` ou `Confiné à ce workspace uniquement`) dans le bandeau / barre supérieure, les workflows multi-étapes et la file d'approbation GuardPort.
  - **Journal de démarrage** : `persistent-ui.ready` publie `persistent_workspace_id` pour l’atelier et `workspace_id` pour l’espace de données lorsqu’il est configuré.
  - **Journal des requêtes** : lorsque le daemon annonce `trace_context_workspace_v1`, la façade lui transmet le `workspace_id` validé dans sa trame de corrélation. Les décisions d’accès continuent d’utiliser les contrôles d’identité et de portée de la requête.

- **Origine dédiée & assets construits** : en déploiement standard (`none`, `one_time_code`, `password`, `oidc`, `trusted_proxy`), `unleash-web` suppose une origine dédiée (ex. `https://unleash.example.com`) et nécessite le bundle compilé `apps/gui-renderer/dist` (`make build` ou `pnpm --dir apps/gui-renderer run build`). Pour un montage derrière préfixe de chemin (ex. `/ui-proxy/workspaces/<id>`), utiliser le profil opt-in `persistent_confined_ui` avec `UNLEASH_WEB_BASE_PATH` (injecte `<meta name="unleash-base-path">` consommé par `webBridge.ts`, les assets, l'API et le flux SSE).
- **Santé & bootstrap** : `GET /api/v1/healthz` sonde le daemon `unleashd` par IPC borné (`200` sain / `503` si socket figé) ; `GET /api/v1/auth/status` retourne `200 OK` JSON (`auth_mode`, `csrf_token`, etc.). En `none` et `trusted_proxy`, cet appel sans cookie de session valide crée une session : au plus 60 créations par minute et par IP client (`X-Forwarded-For` relayé par un proxy de `trusted_proxies`), puis `429` avec `Retry-After`.
- **Anti-CSRF & DNS rebinding** : toute mutation/requête `POST /api/v1/{query,command}/...` valide `Host`, `Origin` (ou `Sec-Fetch-Site`), le cookie de session `HttpOnly` et l'en-tête `X-Unleash-CSRF`.
- **Transaction de connexion OIDC sans état serveur** : `state`, `nonce` et `code_verifier` voyagent scellés (AES-256-GCM, TTL 5 min) dans le cookie `HttpOnly` `__Host-unleash_oidc_tx` (`Secure; SameSite=Lax; Path=/`, sans `Domain`, contre le cookie-tossing inter-sous-domaines). En multi-réplica, la clé dérive de `session_signing_key_file` et le callback aboutit sur n'importe quel réplica ; sans cette clé, elle est propre au processus. Le rejeu est arrêté par le `code` à usage unique de l'IdP.
- **CSP stricte & zéro secret navigateur (`INV-052`)** : les clés API ne transitent pas vers le navigateur ; `allow_web_secret_write_only` est désactivé par défaut (et lié strictement à l'acteur authentifié + clôture durable `secret_import_sessions.state = 'completed'` lorsqu'activé).
- **Rotation du secret client OIDC & confinement TLS sous Kubernetes (`M299` Lot B1/B2 + OpenBao/ESO)** : aucun client ni BFF ne monte jamais la clé privée TLS serveur (`unleash-web-tls` reste exclusivement côté Traefik ; `ovtp-ca` projette uniquement `ca.crt` depuis `ConfigMap`). En Phase 1 (`deploy/k8s/overlays/*`), `init-unleash-web-secrets` exécute `unleash runtime stage-secrets` (natif distroless sans `/bin/sh`) pour copier `OIDC_CLIENT_SECRET` vers `/run/unleash/secrets/unleash_oidc_client_secret` (`0400`) et `unleash-web` attend nativement le socket daemon via `--wait-for-socket-ms 50000`, pendant que les miroirs staging ESO (`deploy/k8s/eso/staging/`) valident la synchronisation OpenBao sans redémarrage. En Phase 2 (`deploy/k8s/eso/cutover/`), `patch-deployment-hot-reload.yaml` monte directement `Secret/ovtp-identity-oidc-secret` en lecture seule (`defaultMode: 288`) sur `/run/secrets/oidc` avec `OIDC_CLIENT_SECRET_FILE=/run/secrets/oidc/OIDC_CLIENT_SECRET`, permettant le rechargement à chaud (`<= 60 s`) sur bascule atomique `..data` sans accès aux secrets `unleashd` (`unleash-dam-bridge` / `ovtp-local-llm-client-tls`). Voir [`deploy/k8s/README.md`](../deploy/k8s/README.md).
- **Flux temps réel SSE** : `GET /api/v1/events` avec reprise `Last-Event-ID` et bornage de connexions simultanées.

## 3. Rôles RBAC (`oidc` / `trusted_proxy`)

Dans [`examples/07-web-ui-and-oidc/unleash-web-oidc.toml`](../examples/07-web-ui-and-oidc/unleash-web-oidc.toml) et [`deploy/web/unleash-web.example.toml`](../deploy/web/unleash-web.example.toml) :
- **`unleash-operator`** (`allowed_roles`) : lecture complète + exécution des commandes autorisées (identité OIDC propagée jusqu'au ledger d'`unleashd`).
- **`unleash-viewer`** autorise la liste des opérations, les requêtes et le flux d’événements. Les commandes et l’import de secret activé sous HTTPS renvoient `403 Forbidden` avant tout appel à `unleashd`.

En OIDC, ajoutez le rôle lecteur à `allowed_roles` pour ouvrir l’accès lorsque cette liste est configurée. `read_only_roles` sert uniquement à préciser les droits après admission. Les rôles génériques du realm et les groupes de connexion ne rendent pas un lecteur opérateur. En cas de cumul, seuls `unleash-operator` et `unleash-admin` admis et non classés en lecture seule autorisent les mutations. Vérifiez les deux listes avant le déploiement, puis reconnectez les sessions existantes pour réévaluer les rôles.

## 4. Démarrer en mode OIDC derrière reverse proxy (`ovtp-ops`)

```sh
make up-oidc
```

Cette cible vérifie le réseau Docker `ovtp-identity`, prépare les certificats et démarre [`deploy/web/compose.ovtp-ops.yaml`](../deploy/web/compose.ovtp-ops.yaml) derrière Nginx/HAProxy sur `https://unleash.ovpt.localhost:17432`. Voir aussi [`deploy/web/README.md`](../deploy/web/README.md) et [`examples/07-web-ui-and-oidc/`](../examples/07-web-ui-and-oidc/README.md).
