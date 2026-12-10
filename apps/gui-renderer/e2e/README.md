# Suite E2E Playwright pérenne — OVPT Unleash (`unleash-web`)

Cette suite vérifie de bout en bout, **sans aucun mock backend**, l’ensemble des parcours utilisateurs, contrôles interactifs, règles de sécurité et scénarios de résilience sur la vraie stack locale :

- **`unleashd`** (daemon Rust sur socket Unix `0600`, `network_mode: none`, SQLite réel)
- **`unleash-web`** (hôte Web Rust + proxy Nginx TLS `https://unleash.ovpt.localhost:17432`)
- **Keycloak 26.8.2 mutualisé** (`/Volumes/personal_folder/ovtp-ops`, realm `unleash`, OIDC Authorization Code + PKCE S256)
- **Serveur fixture modèles local éphémère** (`e2e/helpers/fixtureModelServer.ts`, strictement `127.0.0.1`, `/api/tags`, `/v1/models`, `/v1beta/models`, `UNLEASH_LIVE_TESTS=0`, zéro crédit API dépensé)

## Exécution en 1 commande

Depuis le répertoire `apps/gui-renderer` (ou depuis le cache SSD APFS `/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer` après synchronisation `rsync`) :

```sh
UNLEASH_LIVE_TESTS=0 pnpm test:e2e
```

Pour lancer la preuve d’idempotence (2 exécutions complètes consécutives) :

```sh
UNLEASH_LIVE_TESTS=0 pnpm test:e2e && UNLEASH_LIVE_TESTS=0 pnpm test:e2e
```

## Prérequis locaux

1. Stack `ovtp-ops` démarrée (Keycloak `https://sso.ovpt.test:18440/realms/unleash`) et fichier `/Volumes/personal_folder/ovtp-ops/.state/clients/unleash/handoff.json` présent.
2. Stack `unleash-ovtp-ops` démarrée (`https://unleash.ovpt.localhost:17432`) :
   ```sh
   python3 tools/e2e/stage_ovtp_ops_stack.py --profile release
   docker compose -f deploy/web/compose.ovtp-ops.yaml up -d --force-recreate --wait
   ```
3. Navigateur Chromium / Google Chrome local : `playwright.config.ts` résout automatiquement un binaire déjà installé sur la machine (`PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH`, `~/Library/Caches/ms-playwright/chromium-*`, `/Applications/Google Chrome.app`) sans téléchargement réseau.

## Variables d’environnement optionnelles

| Variable | Valeur par défaut | Rôle |
| --- | --- | --- |
| `UNLEASH_E2E_BASE_URL` | `https://unleash.ovpt.localhost:17432` | URL cible de l’instance `unleash-web` |
| `UNLEASH_E2E_HANDOFF_PATH` | `/Volumes/personal_folder/ovtp-ops/.state/clients/unleash/handoff.json` | Fichier de comptes de test `unleash-operator` / `unleash-viewer` |
| `PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH` | Auto-détection locale | Chemin explicite vers Chromium / Chrome |
| `UNLEASH_E2E_FIXTURE_MODE` | `auto` (`host` ou `auto`) | Force le serveur fixture sur loopback hôte ou boucle locale conteneur `unleashd` |
| `UNLEASH_E2E_FIXTURE_MODEL_URL` | *(auto)* | URL explicite d’un serveur fixture modèles |

## Garanties strictes appliquées sur chaque test

Chaque spec utilise la fixture stricte [`e2e/helpers/strictFixture.ts`](./helpers/strictFixture.ts) qui vérifie automatiquement :

- `0` erreur `console.error` JavaScript
- `0` exception non capturée (`pageerror`)
- `0` requête HTTP `4xx` / `5xx` involontaire
- `0` violation CSP (`securitypolicyviolation`)
- `0 px` de débordement horizontal (`scrollWidth <= clientWidth`) sur Desktop `1440×900`, Tablet `768×1024` et Mobile `390×844`
- `0` UUID brut ni `sub` OIDC sur les surfaces principales visibles
- `0` jargon interne non traduit (`INV-`, `ADR-`, `F019`, `ActionBroker`, `WireDialect`, `SecretRef`, `JournalLock`, `max_inflight`, `NDJSON`, `unleashd`, `approval_v1`) sur les surfaces principales
- `0` secret, mot de passe ou jeton JWT dans `localStorage`, `sessionStorage`, `document.cookie`, le DOM ou les logs (traces et captures activées uniquement sur échec, expurgées de tout secret)

## Registre de couverture interactive

- Version machine : [`e2e/interactive-coverage.json`](./interactive-coverage.json)
- Version lisible : [`e2e/interactive-coverage.md`](./interactive-coverage.md)
