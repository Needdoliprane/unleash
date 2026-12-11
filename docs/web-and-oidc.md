# Interface Web distante (`unleash-web`) & SSO OIDC Keycloak (`ADR-27`)

`unleash-web` (`unleash web serve`) sert exactement le même renderer React/TypeScript (`apps/gui-renderer/dist`) que l'application desktop, en se connectant uniquement au socket Unix local `0600` d'`unleashd` (qui n'ouvre **jamais** de port TCP).

## 1. Les 5 profils d'authentification

| Mode (`auth_mode`) | Usage | Garde-fous fail-closed |
| --- | --- | --- |
| **`none`** | Poste local (`127.0.0.1` uniquement) | Refusé hors loopback sauf opt-in `--allow-unauthenticated-remote` (VPN/tunnel privé) |
| **`one_time_code`** | Accès ponctuel sans annuaire | Code haute entropie (>= 128 bits), TTL court, usage unique |
| **`password`** | Équipe légère | Identifiant + hash PHC Argon2id dans fichier `0600`/`0400`, anti brute-force |
| **`oidc`** | SSO entreprise (Keycloak, IdP OIDC) | Authorization Code + PKCE `S256` côté serveur (BFF) : zéro jeton OIDC exposé au navigateur |
| **`trusted_proxy`** | Proxy authentifiant frontal (mTLS / oauth2-proxy) | En-têtes acceptés uniquement depuis les CIDR listés dans `trusted_proxies` |

## 2. Protections réseau & navigateur

- **Santé & bootstrap** : `GET /api/v1/auth/status` retourne `200 OK` JSON (`auth_mode`, `csrf_token`, etc.).
- **Anti-CSRF & DNS rebinding** : toute mutation/requête `POST /api/v1/{query,command}/...` valide `Host`, `Origin` (ou `Sec-Fetch-Site`), le cookie de session `HttpOnly` et l'en-tête `X-Unleash-CSRF`.
- **CSP stricte & zéro secret navigateur (`INV-052`)** : les clés API ne transitent pas vers le navigateur ; `allow_web_secret_write_only` est désactivé par défaut.
- **Flux temps réel SSE** : `GET /api/v1/events` avec reprise `Last-Event-ID` et bornage de connexions simultanées.

## 3. Rôles RBAC (`oidc` / `trusted_proxy`)

Dans [`examples/07-web-ui-and-oidc/unleash-web-oidc.toml`](../examples/07-web-ui-and-oidc/unleash-web-oidc.toml) et [`deploy/web/unleash-web.example.toml`](../deploy/web/unleash-web.example.toml) :
- **`unleash-operator`** : lecture complète + exécution des commandes autorisées.
- **`unleash-viewer`** : lecture seule ; toute commande de mutation renvoie `403`.

## 4. Démarrer en mode OIDC derrière reverse proxy (`ovtp-ops`)

```sh
make up-oidc
```

Cette cible vérifie le réseau Docker `ovtp-identity`, prépare les certificats et démarre [`deploy/web/compose.ovtp-ops.yaml`](../deploy/web/compose.ovtp-ops.yaml) derrière Nginx/HAProxy sur `https://unleash.ovpt.localhost:17432`. Voir aussi [`deploy/web/README.md`](../deploy/web/README.md) et [`examples/07-web-ui-and-oidc/`](../examples/07-web-ui-and-oidc/README.md).
