# ADR-27 — Interface Web distante opt-in (`unleash-web`), modes d’authentification et sécurité réseau

**Statut : accepté le 7 décembre 2026 sur directive de Louis (complète [ADR-03](ADR-03-rust-gui.md) et [ADR-15](ADR-15-interface-parity-and-pragmatic-rust.md) sans modifier aucun invariant confirmé ; mode strictement opt-in, aucune écoute réseau ouverte par défaut dans `unleashd`).**

## Contexte

La GUI desktop Tauri 2 ([ADR-03](ADR-03-rust-gui.md)) est adaptée à un poste local, mais devient inadaptée lorsqu’une instance persistante d’Unleash tourne H24 dans une sandbox cloud (notamment confinée par `AI-Guard`), une VM ou un serveur distant.

Le renderer `apps/gui-renderer/` est déjà découplé de Tauri (zéro dépendance `@tauri-apps/*`, interface unique `TransportAdapter` à 6 méthodes) et `crates/unleash-gui` n’exécute aucune règle métier (simple adaptateur de `unleash-client` + parseur Markdown `pulldown-cmark` + liste blanche des 200 opérations). Il est donc possible de servir **exactement la même interface** dans un navigateur distant sans dupliquer l’UI ni introduire de second backend.

## Décisions arrêtées

### 1. Hôte Web opt-in séparé (`unleash-web`) et autonomie préservée
- **Zéro impact sur le cœur et le mode local** : `unleashd` conserve exclusivement son socket Unix privé `0600` (aucun port TCP ouvert par défaut, [ipc-and-apis.md](../ipc-and-apis.md)). `unleash-gui`, `unleash-tui` et `unleash-client` n’acquièrent aucune dépendance réseau supplémentaire.
- **Extraction du cœur de présentation agnostique** : les briques sans dépendance Tauri de `unleash-gui` (`registry`, `markdown`, `errors`, état client `unleash-client` avec sink d’événements générique) sont partagées entre l’hôte desktop `unleash-gui` et le nouvel hôte Web opt-in **`crates/unleash-web`** (exposé via `unleash web serve` ou binaire dédié).
- **Mono-tenant par instance (`INV-032`)** : `unleash-web` sert un `unleashd` persistant unique (1 sandbox / 1 instance = 1 autorité = 1 ledger). Ce mode « Hôte Web Distant persistant » est orthogonal aux workers éphémères `worker-missions.v2` ([ADR-25](ADR-25-universal-aifm-hector-execution.md), [ADR-26](ADR-26-event-scale-redundancy-nats.md)). Plusieurs opérateurs autorisés peuvent accéder à la même instance (ex. via rôle Keycloak) avec traçabilité de l’identité authentifiée dans l’audit.
- **Renderer unique** : `apps/gui-renderer` ajoute un adaptateur `webBridge.ts` implémentant `TransportAdapter` (HTTP JSON sur les 200 opérations autorisées + **SSE** `/api/v1/events` avec reprise sur `EventCursor`), sélectionné automatiquement hors runtime Tauri.

### 2. Cinq profils d’authentification configurables et politique fail-closed
L’hôte `unleash-web` embarque nativement son module d’authentification (afin de rester 100 % autonome open source hors AIFM/AI-Guard) et s’intègre proprement derrière un frontal **HAProxy**, **Nginx** ou **AI-Guard ingress** (qui termine TLS et applique le filtrage réseau) :

| Profil | Comportement et usages | Garde-fou fail-closed |
| --- | --- | --- |
| **`local` → `none`** | Défaut en local : bind strict `127.0.0.1` uniquement **et jeton de lancement 256 bits** (fichier `0600` `--launch-token-file` ou fragment `#unleash_launch=`), frontière = même UID que `unleashd` (`OPUS-024`). | Refus absolu de démarrer si l’adresse d’écoute n’est pas loopback ; aucune session émise sans présentation du jeton (`Authorization: Bearer`). |
| **`none` (distant opt-in)** | Aucune authentification applicative dans `unleash-web` (réservé aux déploiements derrière tunnel VPN/Tailscale/SSH ou reverse proxy authentifiant). | Exige un drapeau explicite de l’opérateur (`allow_unauthenticated_remote = true`) et affiche un bandeau d’avertissement permanent dans l’UI. |
| **`one_time_code`** | Code unique à haute entropie généré par la CLI / au démarrage (stocké haché en mémoire, TTL court, usage unique ou échange contre session bornée, révocation immédiate). | Verrouillage anti brute-force + expiration automatique ; jamais écrit dans les logs persistants en clair hors sortie opérateur initiale. |
| **`password`** | Authentification `login / mot de passe` (hachage **Argon2id**, identifiant et hash provisionnés hors dépôt par fichier `0600` ou variable/secret de sandbox). | Anti brute-force / rate-limiting par IP et compte ; comparaison en temps constant ; session cookie signée `HttpOnly; Secure; SameSite=Strict`. |
| **`oidc` (SSO Keycloak)** | Client **OIDC Authorization Code + PKCE S256** natif dans `unleash-web` (BFF), compatible Keycloak (et tout IdP OIDC standard), avec vérification JWKS/signature, `issuer`, `audience`, `nonce`, `state`, filtrage optionnel par rôle/groupe/liste blanche d’utilisateurs et déconnexion révocable. | Les jetons OIDC restent côté serveur `unleash-web` (jamais exposés au JS du navigateur) ; session navigateur portée uniquement par cookie `HttpOnly; Secure; SameSite=Strict`. |

Un mode complémentaire optionnel **`trusted_proxy`** permet en outre de déléguer l’authentification à un reverse proxy frontal qualifié (HAProxy/Nginx/oauth2-proxy/AI-Guard) **uniquement** si la connexion provient d’une adresse `trusted_proxies` explicitement déclarée et porte un en-tête d’identité vérifié (ou mTLS proxy→`unleash-web`). Tout en-tête `X-Forwarded-*` venant d’une source non approuvée est ignoré/rejeté.

### 3. Frontières de sécurité Web et capacités locales sensibles
- **Surface API fermée** : exposition exacte des **200 opérations** rattachées à un groupe `PAR-…` (exclusion permanente de `Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment` ; aucun proxy générique ; `actor_ref` interdit dans les payloads navigateur ; taille plafonnée à `1 MiB` ; rendu Markdown exclusivement via `pulldown-cmark` côté Rust).
- **Durcissement HTTP/navigateur** :
  - CSP stricte (`default-src 'self'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; object-src 'none'; form-action 'self'`), en-têtes `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cross-Origin-Opener-Policy: same-origin` ;
  - Protection **CSRF & DNS rebinding** sur toutes les mutations et l’ouverture SSE : validation stricte de `Host`, `Origin` et `Sec-Fetch-Site` + jeton CSRF dédié ou double-submit pour les appels `POST` ;
  - En exposition hors loopback, **HTTPS obligatoire** (soit TLS natif `rustls`, soit `X-Forwarded-Proto: https` issu d’un proxy de `trusted_proxies`) ; refus fail-closed de servir des cookies de session en clair hors loopback sauf opt-in explicite de test local.
- **Secrets (`BeginSecretImport`, `INV-052`)** : par défaut en mode web, `completeNativeSecretImport` reste désactivé (`undefined`, comportement fail-closed déjà géré par le renderer) afin qu’aucun octet de secret fournisseur ne transite par le navigateur ; les secrets sont provisionnés côté sandbox/CLI/coffre/AI-Guard. Une option explicite **write-only** (`allow_web_secret_write_only = true`, désactivée par défaut) pourra être activée uniquement sous **HTTPS + authentification forte (`oidc` ou `password`)** pour les sandboxes 100 % administrées au navigateur, avec zéro lecture retour et zéroïsation mémoire immédiate.
- **OAuth connecteurs (Google Drive / OneDrive)** : le flux loopback `127.0.0.1` (`RFC 8252`) reste limité aux accès locaux ; en mode distant, l’UI signale explicitement la limite tant qu’un callback HTTPS dédié n’est pas qualifié.
- **Multi-onglets / multi-sessions** : gestion explicite des abonnements SSE concurrents (plafond borné par session et global, heartbeat, reconnexion sans perte sur `EventCursor` et gestion propre de `ResyncRequired`).

## Conséquences

- Les contrats détaillés (configuration, routes HTTP/SSE, flux OIDC/password/OTP/none, modèles HAProxy/Nginx, menaces et critères de qualification) sont consignés dans [remote-web-ui.md](../../specs/remote-web-ui.md).
- Aucune preuve runtime n’est revendiquée tant que la suite de tests (parité 200 opérations, sécurité CSRF/Origin/CSP/brute-force/canaris secrets, OIDC Keycloak réel, HAProxy/Nginx SSE) n’a pas été exécutée.
