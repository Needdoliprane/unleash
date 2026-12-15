# Exemple 07 — Interface Web distante (`unleash-web`) & SSO OIDC Keycloak

## Objectif

Configurer et tester les deux modes principaux d'`unleash-web` (`unleash web serve`, ADR-27) sans jamais ouvrir de port TCP sur `unleashd` :

1. **Mode local loopback (`unleash-web-local.toml`)** : `auth_mode = "none"` strictement limité à `127.0.0.1` avec jeton de lancement 256 bits (`--launch-token-file` `0600`, même UID) et protection CSRF (`Origin`, `X-Unleash-CSRF`, `Sec-Fetch-Site`).
2. **Mode SSO OIDC Keycloak (`unleash-web-oidc.toml`)** : Authorization Code + PKCE S256 derrière reverse proxy TLS (`ovtp-ops`), rôles `unleash-operator` (lecture + mutations) vs `unleash-viewer` (lecture seule, 403 sur mutations).

## Lancer en 1 commande

```sh
make example-07-web-oidc
```

Ou directement :

```sh
sh examples/07-web-ui-and-oidc/run.sh --check
sh examples/07-web-ui-and-oidc/run.sh
```

## Fichiers clés

- [`unleash-web-local.toml`](unleash-web-local.toml) : configuration loopback prête à l'emploi.
- [`unleash-web-oidc.toml`](unleash-web-oidc.toml) : configuration OIDC Keycloak PKCE S256 (`ovtp-ops`).
- [`run.sh`](run.sh) : démarre un `unleashd` + `unleash web serve --config` temporaire, vérifie `GET /api/v1/auth/status`, `POST /api/v1/query/GetDaemonStatus` avec CSRF, le rejet fail-closed d'une `Origin` étrangère (`403`) et la sonde optionnelle `:17432`.

## Résultat attendu

- `GET /api/v1/auth/status` retourne `200 OK` avec `auth_mode` et `csrf_token`.
- Une requête IPC sans ou avec mauvaise `Origin` est refusée fail-closed.
- La configuration OIDC passe la validation TOML stricte (`deny_unknown_fields`).
