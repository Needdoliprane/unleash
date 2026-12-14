# Spécification — Interface Web distante opt-in (`unleash-web`, `ADR-27`)

Références canoniques : [ADR-27](../architecture/adr/ADR-27-remote-web-ui.md) · [ADR-03](../architecture/adr/ADR-03-rust-gui.md) · [ADR-15](../architecture/adr/ADR-15-interface-parity-and-pragmatic-rust.md) · [security-boundaries.md](../architecture/security-boundaries.md) · [ipc-and-apis.md](../architecture/ipc-and-apis.md) · [gui-cli-tui.md](gui-cli-tui.md).
Statut : spécification cible pré-V1 arrêtée le 7 décembre 2026 ; aucune preuve runtime affirmée ici (`product_test_status: not_run`).

## 1. Architecture cible et séparation des crates

```text
Navigateur distant (apps/gui-renderer/dist + webBridge.ts)
        │  HTTPS (TLS 1.3)
        ▼
[Optionnel] Reverse Proxy frontal (HAProxy / Nginx / AI-Guard ingress)
        │  HTTP interne ou mTLS + X-Forwarded-* (depuis trusted_proxies uniquement)
        ▼
crates/unleash-web (hôte Rust opt-in : auth, CSRF/Origin, CSP, assets, HTTP/SSE)
        │  partage le cœur de présentation agnostique de unleash-gui
        ▼
crates/unleash-client (UDS 0600, Hello, corrélation, EventSynchronizer)
        │
        ▼
unleashd (1 autorité = 1 ledger = 1 sandbox H24, inchangé)
```

- **Extraction du cœur commun** : les modules agnostiques de `unleash-gui` (`registry`, `markdown`, `errors`, validation payload `MAX_GUI_PAYLOAD_BYTES`, façade d’état générique sur un sink d’événements) sont partagés sans duplication avec `crates/unleash-web`.
- **Autonomie stricte** : `unleashd`, `unleash-client`, `unleash-tui` et `unleash-gui` n’ont aucune dépendance vers `unleash-web`. `unleash-web` n’a aucune dépendance sur `rusqlite`, `sqlx` ou `unleash-store`, interdit `unsafe` (`#![forbid(unsafe_code)]`) et ne lit/n’écrit jamais sous `.claude/` (`INV-046`).

## 2. Configuration et profils d’authentification

Exemple de configuration opt-in (`[web]` ou fichier dédié passé à `unleash web serve --config <chemin>`) :

```toml
[web]
listen_addr = "127.0.0.1:7432"          # Défaut : loopback strict
public_origin = "https://unleash.example.com"  # Requis hors loopback (vérification Origin/OIDC)
dist_dir = "/usr/share/unleash-web/dist"       # Bundle statique compilé (`apps/gui-renderer/dist`)
auth_mode = "oidc"                      # "none" | "one_time_code" | "password" | "oidc" | "trusted_proxy"
allow_unauthenticated_remote = false    # Opt-in explicite requis si auth_mode="none" hors loopback
allow_insecure_http_remote = false      # Fail-closed : refuse sessions hors HTTPS sur non-loopback
allow_web_secret_write_only = false     # Défaut : BeginSecretImport désactivé dans le navigateur
trusted_proxies = ["127.0.0.1/32", "::1/128"]
session_ttl_secs = 28800                # 8 heures
session_idle_timeout_secs = 3600        # 1 heure d'inactivité
max_concurrent_sse_per_session = 8
max_concurrent_sse_global = 64

# Section TLS natif optionnelle (`rustls`) lorsque `unleash-web` termine lui-même HTTPS
# (laisser absente/commentée derrière Nginx, HAProxy ou un ingress TLS) :
# [web.tls]
# cert_file = "/run/secrets/unleash-web/tls_fullchain.pem"
# key_file = "/run/secrets/unleash-web/tls_privkey.pem"

[web.auth.oidc]
issuer_url = "https://sso.example.com/realms/ovpt"
client_id = "unleash-web"
client_secret_file = "/run/secrets/unleash_oidc_client_secret"  # Mode 0600/0400 (ou 0440 K8s `..data/`), optionnel si client public PKCE
ca_cert_file = "/etc/unleash-web/pki/idp-ca.pem"                # Optionnel : chaîne publique d'AC pour PKI interne (rustls)
scopes = ["openid", "profile", "email"]
allowed_roles = ["unleash-operator"]    # Obligatoire en OIDC (liste vide refusée au démarrage)
allowed_subjects = []                   # Liste blanche optionnelle de sub/email

[web.auth.password]
username = "admin"
password_hash_file = "/run/secrets/unleash_web_argon2.hash"     # Hash Argon2id, jamais en clair

[web.auth.one_time_code]
code_ttl_secs = 300                     # 5 minutes
single_use = true                       # Invalidé dès échange contre cookie de session

[web.auth.trusted_proxy]
user_header = "X-Forwarded-User"        # Lu uniquement si peer IP ∈ trusted_proxies
groups_header = "X-Forwarded-Groups"
required_group = "unleash-operator"
```

### Matrice des 5 modes demandés
1. **`local → none`** : `listen_addr` en loopback (`127.0.0.1` ou `::1`) + `auth_mode = "none"`. Exige un **jeton de lancement 256 bits** (`--launch-token-file` en `0600` ou fragment `#unleash_launch=` effacé par le renderer, présenté en `Authorization: Bearer` sur `GET /api/v1/auth/status`) afin d’aligner la frontière sur le même UID que `unleashd` (autre UID local ou conteneur en réseau hôte → refusé sans jeton, `OPUS-024`).
2. **`none` distant** : `listen_addr` non-loopback + `auth_mode = "none"` → **refusé au démarrage** tant que `allow_unauthenticated_remote = true` n’est pas positionné explicitement (cas VPN / Tailscale / tunnel privé). Bandeau d’avertissement permanent dans l’UI.
3. **`one_time_code`** : génère un code cryptographique aléatoire (`getrandom`, entropie ≥ 128 bits, format lisible borné), affiché une seule fois sur la sortie opérateur ou écrit dans un fichier `0600`, conservé uniquement sous forme hachée en mémoire, expirant après `code_ttl_secs` et invalidé après usage (`single_use = true`).
4. **`password`** : vérification en temps constant d’un hash **Argon2id**, verrouillage temporaire et rate-limiting progressif sur échecs répétés (anti brute-force), aucune journalisation du mot de passe.
5. **`oidc` (Keycloak)** : flux **Authorization Code + PKCE S256** complet porté par `unleash-web` (BFF) :
   - `GET /api/v1/auth/oidc/login` : génère `state`, `nonce`, `code_verifier` (stockés dans cookie chiffré/signé court ou état serveur borné) et redirige vers l’endpoint d’autorisation découvert via `.well-known/openid-configuration` (HTTPS vérifié `rustls`, CA custom supportée pour PKI interne).
   - `GET /api/v1/auth/oidc/callback` : échange le `code`, vérifie la signature JWT contre JWKS, `iss`, `aud`, `exp`, `nbf`, `nonce`, ainsi que `allowed_roles` / `allowed_subjects` (fail-closed si vide ou manquant quand configuré).
   - Après admission, un rôle lecteur standard ou de `read_only_roles` reste en lecture seule en présence de groupes et de rôles génériques. Pour un utilisateur cumulant plusieurs rôles, seul `unleash-operator` ou `unleash-admin` admis et non classé en lecture seule permet les mutations. Les contrôles d’autorisation du daemon restent applicables.
   - Les jetons `access_token`, `id_token` et `refresh_token` restent sur le serveur `unleash-web`. Le navigateur reçoit un cookie de session `HttpOnly; Secure; SameSite=Strict`, opaque par défaut ou signé pour le partage entre réplicas.
   - Le réplica qui importe une session signée respecte l’échéance d’origine et son propre plafond depuis l’émission. Un accès ne renouvelle que le délai d’inactivité. L’expiration locale entraîne un refus de réimportation dans la limite du cache de révocations. Le partage de la clé ne distribue ni les révocations ni les dates de dernière activité.
   - `POST /api/v1/auth/logout` : détruit la session côté serveur et propose/exécute la fin de session OIDC (`end_session_endpoint`) si disponible.

## 3. Contrat HTTP / SSE et pont `webBridge.ts`

### Routes HTTP fermées (aucun proxy générique)
- **Statique** : `GET /` et `GET /assets/*` servent le bundle embarqué ou vérifié `apps/gui-renderer/dist` avec CSP stricte et `X-Content-Type-Options: nosniff`.
- **Auth & session** :
  - `GET /api/v1/auth/status` retourne notamment `{ auth_mode, authenticated, actor_label, read_only, csrf_token, unauthenticated_remote_warning, remote_mode, secure_context_required_for_clipboard, capabilities: { secret_write_only, remote_oauth } }`. Les sondes de santé locales munies d’un en-tête `Host` valide reçoivent `200`. Le serveur émet un cookie de session uniquement sous HTTPS ou en loopback.
  - Quand `read_only` est vrai, la barre de navigation indique la lecture seule et désactive la création de projet et d’espace de travail. Le pont Web n’envoie aucune commande et conserve les consultations. Le serveur vérifie les droits à chaque requête.
  - `POST /api/v1/auth/login` (modes `password` / `one_time_code`), `GET /api/v1/auth/oidc/login`, `GET /api/v1/auth/oidc/callback`, `POST /api/v1/auth/logout`.
- **Opérations métier (les 200 opérations `PAR-*` uniquement)** :
  - `POST /api/v1/query/{operation}` : exécute une `OperationKind::Query` de la liste blanche (`GuiQueryInput` → `QueryResponse`).
  - `POST /api/v1/command/{operation}` : exécute une `OperationKind::Command` de la liste blanche (`GuiCommandInput` → `CommandReceipt`).
  - `POST /api/v1/markdown` : parse un Markdown non fiable côté Rust (`pulldown-cmark`) en `MarkdownDocumentAst`.
  - `GET /api/v1/operations` : retourne la liste exacte des 200 opérations exposées.
  - Refus `403` / `404` systématique pour `Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment` et toute opération inconnue.
- **Flux temps réel SSE (`SubscribeEvents`)** :
  - `GET /api/v1/events?project_id=...&aggregate_id=...&batch_limit=...&stream_id=...&after_sequence=...`
  - Content-Type `text/event-stream; charset=utf-8`, en-têtes `Cache-Control: no-cache, no-transform` et `X-Accel-Buffering: no` (désactivation du buffering Nginx/HAProxy).
  - Émet des événements JSON sérialisés `GuiStreamNotification` (`snapshot_loaded`, `events`, `disconnected`) avec `id: <stream_id>:<sequence>` et heartbeat commentaire (`: keepalive\n\n`) toutes les 15 s pour traverser les proxies sans coupure.
  - Reprise sur reconnexion via `EventCursor` et gestion complète de `ResyncRequired`.
  - Dans un abonnement, ignorer un lot d’événements dont la séquence est inférieure à la dernière séquence acceptée du même flux. Le curseur JSON accepté détermine aussi `Last-Event-ID`. Un nouvel instantané peut réinitialiser cette position. Un autre abonnement démarre avec son propre curseur.
- **Import de secret optionnel (désactivé par défaut)** :
  - Si `allow_web_secret_write_only = false` (défaut), l’endpoint n’est pas monté (`404`) et `webBridge.ts` laisse `completeNativeSecretImport = undefined`.
  - Si activé explicitement sous HTTPS + auth forte (`oidc` ou `password`), endpoint `POST /api/v1/secrets/import-write-only` lié à une session `BeginSecretImport` active, stockant directement dans le backend coffre/secrets de la sandbox sans jamais relire ni renvoyer la valeur (`Zeroizing`).

### Pont frontend `apps/gui-renderer/src/ipc/webBridge.ts`
- Implémente l’interface exacte `TransportAdapter` de `apps/gui-renderer/src/ipc/types.ts`.
- Sélection automatique dans `App.tsx` : si `window.__TAURI_INTERNALS__` est présent → `createTauriTransportAdapter()` ; sinon (hors mode `?demo=1`) → `createWebTransportAdapter()`.
- Ajoute un écran de connexion minimal respectant le [design system OVPT](../design/visual-design-system.md) (bouton SSO Keycloak, formulaire login/mdp, ou saisie de code unique selon `/api/v1/auth/status`, plus bouton de déconnexion et indicateur d’acteur/mode d’auth).
- Zéro logique métier, zéro stockage de jeton dans `localStorage` ou `sessionStorage`.

## 4. Intégration HAProxy, Nginx et `AI-Guard`

Exigences opérationnelles à livrer sous forme de modèles de configuration vérifiés :
- **Terminaison TLS** sur le frontal (TLS 1.3 / 1.2 durci, HSTS), forwarding vers `unleash-web` sur loopback ou réseau privé interne.
- **SSE temps réel** :
  - **Nginx** : `proxy_http_version 1.1; proxy_buffering off; proxy_cache off; proxy_read_timeout 3600s; chunked_transfer_encoding off;`.
  - **HAProxy** : `timeout tunnel 1h`, `option http-buffer-request` désactivé sur `/api/v1/events`, forwarding `X-Forwarded-For` et `X-Forwarded-Proto`.
- **Confinement `AI-Guard`** : l’exposition entrante de `unleash-web` passe par l’ingress dédié (jamais directement depuis les processus enfants du projet ni en ouvrant le réseau egress des workers).

## 5. Modèle de menace, audit et critères de qualification

1. **Anti-CSRF & DNS Rebinding** : toute requête mutante (`POST`) et ouverture SSE vérifie `Host` (contre `public_origin` ou loopback), `Origin`, `Sec-Fetch-Site` et un en-tête `X-Unleash-CSRF` lié à la session.
2. **Brute-force & DoS** : rate-limiting borné sur `/api/v1/auth/login` et sur la création de sessions sans cookie via `GET /api/v1/auth/status` (`none`, `trusted_proxy` : 60/min par IP client), plafond de taille de corps (`1 MiB`), plafond de connexions SSE par session (`8`) et global (`64`), timeouts de lecture/écriture stricts.
3. **Audit de l’acteur distant** : chaque connexion, échec d’auth, déconnexion et action mutante journalise l’identité authentifiée (`oidc:sub`, `password:username`, `otp:<hash_prefix>`, `proxy:<user>`, `local:none`), sans aucun secret ni cookie en clair.
4. **Limites explicites documentées et affichées** :
   - `navigator.clipboard.writeText` requiert un contexte sécurisé (HTTPS ou `localhost`) ;
   - OAuth connecteurs Drive/OneDrive en loopback `127.0.0.1` reste une opération locale jusqu’à qualification d’un callback HTTPS dédié ;
   - En sandbox Linux headless sans DBus Secret Service, le stockage des secrets repose sur le backend configuré pour la sandbox (coffre/env monté/AI-Guard).
5. **Preuves attendues avant adoption production** :
   - Suite de parité : les 200 opérations autorisées répondent à l’identique via `unleash-web`, les 4 opérations interdites (`Hello`, `RecordClaim`, `RecordObservation`, `RecordJudgment`) sont refusées ;
   - Tests sécurité négatifs : CSRF sans jeton, mauvais `Origin`, `Host` falsifié (DNS rebinding), `X-Forwarded-User` depuis IP non approuvée, brute-force `password`/`one_time_code`, démarrage `none` non-loopback refusé sans opt-in, canaris secrets absents des logs/réponses/DOM ;
   - Tests de flux SSE : reconnexion sur `EventCursor`, `ResyncRequired`, multi-onglets concurrents, traversée réelle d’un frontal Nginx/HAProxy sans buffering ;
   - Test OIDC réel contre Keycloak (Authorization Code + PKCE S256, contrôle de rôle, déconnexion) ;
   - Zéro régression sur `unleashd`, `unleash-gui` (Tauri) et `unleash-tui`.
