# OVPT Unleash — Orchestrateur local d'agents & de workflows durables

[![Licence Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

**OVPT Unleash** est un orchestrateur local open-source (licence **Apache-2.0**) composé d'un daemon Rust par utilisateur (`unleashd`), d'un ledger SQLite durable, d'un moteur de workflows bornés (`unleash.workflow.v1.2`), d'automatisations déterministes sans appel modèle (`F019`), d'une passerelle d'exécution multi-fournisseurs (`ADR-28` cloud, locaux et auto-hébergés mTLS), d'une interface complète en **parité CLI / TUI / GUI / Web distante (`unleash-web`)** et d'un port de contrôle sécurité **AI-Guard (`GuardPort v1.1`)**.

> [!NOTE]
> Les documents historiques de conception restent archivés dans [`LIRE-MOI.md`](LIRE-MOI.md), [`SYNTHESE.md`](SYNTHESE.md) et `.claude/` (jamais lus ni modifiés à l'exécution par le produit). Pour démarrer et exploiter Unleash V1 aujourd'hui, suivez ce README et [`docs/`](docs/README.md).

---

## Démarrer en 5 minutes

Depuis un clone propre sur macOS ou Linux :

```sh
make doctor      # 1. Vérifie outils (rustc/cargo, node/pnpm, docker, curl, openssl) et ports locaux
make quickstart  # 2. Compile si besoin, amorce SQLite hors dépôt et démarre unleashd + unleash-web
make demo        # 3. Crée un projet + une mission, valide/publie un workflow v1.2 et exécute un run
```

Une fois `make quickstart` terminé :
- Interface Web : ouvrez le lien `http://127.0.0.1:7432/#unleash_launch=…` affiché par `make quickstart` (jeton `0600` dans `$(DATA_ROOT)/runtime/unleash-web.launch-token`)
- TUI terminal complète : `make up-tui`
- Smoke test complet (< 30 s) : `make test-quick`
- Arrêt propre sans orphelin : `make down`

---

## Architecture V1

```mermaid
flowchart LR
    subgraph Clients["Clients reconnectables (zéro règle métier locale)"]
        CLI["unleash CLI"]
        TUI["unleash-tui (Ratatui)"]
        WEB["unleash-web (ADR-27)\nnone | OTP | Argon2id | OIDC | proxy"]
        GUI["Tauri GUI + gui-renderer"]
    end

    subgraph Authority["Autorité unique par utilisateur OS (INV-032)"]
        DAEMON["unleashd (Rust)\nSocket Unix 0600 · network_mode: none"]
        SQLITE[("SQLite WAL\n(Moteur V1 actif)\n[MySQL ADR-21: fail-closed V1]")]
        PTY["unleash-process-host\nTerminaux PTY & bwrap/Seatbelt"]
        SSE["SSE /api/v1/events\n+ opt-in worker-missions.v2\n(NATS JetStream au-dessus dans AIFM C12)"]
    end

    subgraph External["Modèles IA & Sécurité"]
        ROUTER["Routeur ADR-28 (reqwest + rustls)\nOpenAI · Anthropic · Gemini x-goog-api-key\nOllama · LM Studio · llama.cpp · MLX · vLLM · mTLS"]
        GUARD["AI-Guard (GuardPort v1.1)\nHTTPS mTLS + HMAC + approval_v1"]
    end

    CLI --> DAEMON
    TUI --> DAEMON
    WEB --> DAEMON
    GUI --> DAEMON
    DAEMON --> SQLITE
    DAEMON --> PTY
    DAEMON --> SSE
    DAEMON --> ROUTER
    DAEMON <-->|allow / deny / require_approval| GUARD
```

---

## Aperçu des écrans

| Dialogue multi-LLM & routage ADR-28 | Workbench workflows 26 étapes |
| --- | --- |
| ![Dialogue multi-LLM](docs/assets/chat-multi-llm.png) | ![Workbench workflows](docs/assets/workflow-26-steps-workbench.png) |

| Approbation humaine GuardPort v1.1 | Parc fournisseurs & budgets |
| --- | --- |
| ![Approbation humaine GuardPort](docs/assets/guardport-human-approval.png) | ![Parc fournisseurs et budgets](docs/assets/providers-fleet-budget.png) |

---

## Base de développement

Après `make build`, lancer `make seed` avec une racine de développement dédiée.
La commande appelle `unleash dev seed --data-root <chemin-absolu>` pour créer
le jeu de données et conserve une base déjà initialisée. Le chemin par défaut
est `$HOME/.unleash-dev`. Voir [ADR-23](.claude/architecture/adr/ADR-23-current-database-schema.md).

## Ouvrir l’interface graphique sur macOS

Dans une session graphique, avec les dépendances du renderer installées
et le daemon de développement démarré par `make up`, construire le renderer
puis ouvrir le client Tauri sur le socket du daemon.

```sh
pnpm --dir apps/gui-renderer build
cargo run --locked -p unleash-gui -- --socket "${DATA_ROOT:-$HOME/.unleash-dev}/runtime/rdv/daemon.sock"
```

## Quel mode lancer ?

| Mode souhaité | Commande `make` | Cas d'usage & frontière technique V1 |
| --- | --- | --- |
| **Développement local Web + Daemon** | `make up` | `unleashd` + `unleash web serve` sur `127.0.0.1:7432` (`auth_mode = none` + jeton de lancement `0600`) avec données sous `$(HOME)/.unleash-dev` |
| **Terminal TUI interactif** | `make up-tui` | Ouvre `unleash-tui` en parité fonctionnelle complète avec la GUI |
| **Docker Compose autonome (SQLite)** | `make up-web-docker` | Pile conteneurisée [`deploy/web/compose.local.yaml`](deploy/web/compose.local.yaml) (`unleashd` `network_mode: none`, Web sur `127.0.0.1:17433`) |
| **Docker + SSO OIDC Keycloak** | `make up-oidc` | Pile [`deploy/web/compose.ovtp-ops.yaml`](deploy/web/compose.ovtp-ops.yaml) raccordée au réseau `ovtp-identity` (`https://unleash.ovpt.localhost:17432`) |
| **Validation barrière MySQL (`ADR-21`)** | `make up-mysql` | En V1, SQLite est l'unique moteur actif ; `StorageBackend::MySql` échoue fail-closed (`StorageBackendUnavailable`). Lance `t_f001_006_startup_barrier` |
| **Temps réel SSE & Contrat `ADR-26`** | `make up-nats` | Zéro dépendance NATS dans Unleash (`INV-032`). Valide `/api/v1/events` SSE et qualifie `worker_missions_v2_batch` |
| **Supervision AI-Guard (`GuardPort v1.1`)** | `make up-guard` | Démontre `https_mtls` + HMAC + `allow` / `deny` / `require_approval` (`approval_v1`) + kill-switch |
| **Kubernetes DEV / QA** | `make k8s-dry-run` / `make up-k8s-dev` | Image distroless `cc-debian13:nonroot` (zéro shell, `unleash runtime`), `CiliumNetworkPolicy` L7 `toFQDNs`, VAP `ovpt-pod-runtime-hardening` (`0` warning), overlays [`dev`](deploy/k8s/overlays/dev/kustomization.yaml), [`qa`](deploy/k8s/overlays/qa/kustomization.yaml), [`dev-gvisor`](deploy/k8s/overlays/dev-gvisor/kustomization.yaml) & OpenBao + ESO ([`deploy/k8s/README.md`](deploy/k8s/README.md)) |
| **Kubernetes Airgap B2B (Stack 2)** | `kubectl apply -k deploy/k8s/overlays/homelab-dev-airgap` | Overlays isolés [`homelab-dev-airgap`](deploy/k8s/overlays/homelab-dev-airgap/kustomization.yaml) & [`homelab-qa-airgap`](deploy/k8s/overlays/homelab-qa-airgap/kustomization.yaml) (`unleash-airgap`, zéro egress Internet, `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` mTLS — voir [`deploy/k8s/README.md`](deploy/k8s/README.md)) |
| **Kubernetes QA Démo Publique** | `kubectl --context qa apply --dry-run=server -k deploy/k8s/overlays/qa-demo` | Overlays additifs [`qa-demo`](deploy/k8s/overlays/qa-demo/kustomization.yaml) (`unleash.cloud.demo.ovpt.ai`) & [`homelab-qa-airgap-demo`](deploy/k8s/overlays/homelab-qa-airgap-demo/kustomization.yaml) (`unleash.airgap.demo.ovpt.ai`, voir [`deploy/k8s/README.md`](deploy/k8s/README.md)) |

---

## Carte de la documentation & des exemples

- **Documentation complète** : [`docs/README.md`](docs/README.md)
  - [`docs/quickstart.md`](docs/quickstart.md) — Du `git clone` au premier workflow exécuté
  - [`docs/QUICK_TEST_V1.md`](docs/QUICK_TEST_V1.md) — Guide de Recette Express V1 (« 10 minutes chrono » : URLs live Local/DEV/QA, comptes/rôles sans secret & 5 parcours navigateur)
  - [`docs/V1-SIGN-OFF-REPORT.md`](docs/V1-SIGN-OFF-REPORT.md) — Rapport Exécutif V1 Sign-Off (verdict composant vs écosystème, audits `0 P0 / 0 P1`, supply chain OCI & Top 3 vidéos 1080p)
  - [`docs/audit-closure-matrix.md`](docs/audit-closure-matrix.md) — Matrice de clôture croisée Audits Opus 5.5 (`31/31`) + Astra 6.3 (`32/32`)
  - [`docs/workflows.md`](docs/workflows.md) — Conception, validation RFC 8785, simulation et exécution (`sequence`, `choice`, `parallel`, `for_each`)
  - [`docs/providers.md`](docs/providers.md) — OpenAI, Anthropic, Google Gemini (`x-goog-api-key`), Ollama, LM Studio, `llama.cpp`, MLX, vLLM & endpoints mTLS
  - [`docs/automations-and-agents.md`](docs/automations-and-agents.md) — Automatisations F019 déterministes, hiérarchie `N+2`/`N+1`/`N`, PTY & frontière Q-21
  - [`docs/web-and-oidc.md`](docs/web-and-oidc.md) — `unleash-web` (`unleash web serve`), 5 profils d'authentification, Keycloak OIDC & reverse proxy
  - [`docs/ai-guard-integration.md`](docs/ai-guard-integration.md) — `GuardPort v1.1`, approbation humaine, kill-switch & mode Worker Zero-Secret (inclut la consommation des pièces jointes assainies CDR via le bundle `aifm.workflow-execution.v1` dans `unleash-aifm-bootstrap`)
  - [`docs/deployment.md`](docs/deployment.md) — Comparatif Local, Compose, SQLite/MySQL ADR-21, SSE/NATS ADR-26 & Kubernetes DEV/QA
  - [`docs/TRADEMARKS.md`](docs/TRADEMARKS.md) — Politique de marques Apache-2.0 §6, non-affiliation (Unleash AS / `getunleash.io`) & statut `COMP-008`
  - [`docs/troubleshooting.md`](docs/troubleshooting.md) — Dépannage ports, `/run/user/<uid>`, montage réseau, trousseau OS & `make reset CONFIRM=1`
- **8 exemples exécutables** : [`examples/README.md`](examples/README.md) (`make examples-check` et `make examples-all`)
- **Toutes les commandes `make`** : [`Makefile`](Makefile) (`make help`)
- **Veille CVE automatique (CVE-Watch)** : [`.github/workflows/cve-watch.yml`](.github/workflows/cve-watch.yml) tourne sur runners publics GitHub-hosted (`ubuntu-24.04`) toutes les 6 h (`30 0,6,12,18 * * *` UTC) selon [`.github/cve-watch.json`](.github/cve-watch.json) (image `unleash`, Rust, `apps/gui-renderer` pnpm, binaires épinglés dont `cosign` / `syft` / `trivy` / `docker-scout` / `cargo-deny`). Les PR externes/forks sont strictement exclues et n'accèdent à aucun secret (`CVE_BOT_TOKEN`, `DOCKERHUB_*`). [`.github/workflows/cve-auto-tag.yml`](.github/workflows/cve-auto-tag.yml) applique la garde CalVer alignée `vYY.MM.DD.FIX` (zéro tag solitaire hors train OVPT).
