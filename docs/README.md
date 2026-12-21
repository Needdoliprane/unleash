# Documentation OVPT Unleash (V1)

Bienvenue dans la documentation opérationnelle d'OVPT Unleash. Tous les guides ci-dessous reflètent le comportement réel du code compilé et des commandes du [`Makefile`](../Makefile).

## Parcours par profil

### 1. Découvrir en 5 minutes & Recette Express V1
- [**Guide Quickstart**](quickstart.md) — Prérequis, `make doctor`, `make quickstart`, Web UI, TUI et premiers pas CLI.
- [**Guide de Recette Express V1 (« 10 minutes chrono »)**](QUICK_TEST_V1.md) — URLs live (Compose `:17432`/`:17434`/`:17435`, K8s DEV/QA, VictoriaLogs, Keycloak, Scribe, AI-Guard), comptes/rôles sans secret et 5 parcours guidés reliés au catalogue 1080p.
- [**Exemples 01 & 02**](../examples/01-first-project-and-mission/README.md) — Créer un projet, assigner une mission et exécuter un workflow linéaire.

### 2. Créer mon premier workflow
- [**Guide Workflows v1.2**](workflows.md) — DSL fermé, normalisation RFC 8785, simulation `SimulateWorkflow`, branchements (`choice`), parallélisme (`parallel`) et lots bornés (`for_each`).
- [**Exemples 02, 03 & 04**](../examples/README.md) — Progressions simple → intermédiaire → multi-étapes.

### 3. Brancher mes modèles IA
- [**Guide Fournisseurs & Modèles (ADR-28)**](providers.md) — OpenAI, Anthropic, Google Gemini (Neon/Carbon/Flash/Pro), Ollama, LM Studio, `llama.cpp`, MLX, vLLM et serveurs privés mTLS.
- [**Exemple 06 — Configurations fournisseurs**](../examples/06-providers-configuration/README.md) — 9 profils JSON prêts à valider.

### 4. Automatisations, Agents & Sécurité AI-Guard
- [**Guide Automatisations & Agents**](automations-and-agents.md) — Templates F019 sans LLM (`model_policy=forbidden`), hiérarchie `N+2`/`N+1`/`N`, PTY `unleash-process-host` et déclenchement externe Q-21.
- [**Guide Intégration AI-Guard**](ai-guard-integration.md) — Protocole `GuardPort v1.1` mTLS + HMAC-SHA256, `approval_v1`, kill-switch et mode Worker Zero-Secret (`ADR-25`).

### 5. Déployer en équipe / Kubernetes & Dépanner
- [**Guide Web & SSO OIDC**](web-and-oidc.md) — `unleash web serve` (`ADR-27`), 5 modes d'auth, reverse proxy Nginx/HAProxy/AI-Guard et Keycloak `ovtp-ops`.
- [**Guide Déploiement & Exploitation**](deployment.md) — Natif, Docker Compose, frontière SQLite/MySQL (`ADR-21`), SSE & contrat NATS (`ADR-26`) et K8s DEV/QA.
- [**Guide Haute Disponibilité (HA)**](deployment-ha.md) — Profils `HA-Warm-Recovery` et `HA-Active` (`replicas: 2`, cookies signés `u1.*`, `Lease` K8s).
- [**Guide Dépannage (FAQ)**](troubleshooting.md) — Solutions aux erreurs courantes (ports, `/run/user/<uid>`, trousseau, Docker, `make reset CONFIRM=1`).
- [**Politique de marques & non-affiliation (`COMP-008`)**](TRADEMARKS.md) — Portée Apache-2.0 §6, non-affiliation Unleash AS (`getunleash.io`), règles de fork et statut `EXT-OSS`.
- [**Rapport Exécutif V1 Sign-Off (`Feu Vert / Feu Rouge`)**](V1-SIGN-OFF-REPORT.md) — Synthèse décisionnelle composant Unleash V1 vs Tampon Écosystème OVPT, digests OCI `ASTRA-120`, Top 3 vidéos 1080p et commande humaine `v1.0.0`.
- [**Matrice de Clôture Croisée Audits Opus 5.5 + Astra 6.3**](audit-closure-matrix.md) — Suivi constat par constat (`OPUS-001..203` & `ASTRA-001..200`), colonnes `code_sha`/`test_cmd`/`live_env_verified`/`verdict` et clôtures M79/M83/M86.
- [**Matrices de Qualification M86**](deployments-matrix.md) — [Déploiements (`10` conditions)](deployments-matrix.md) · [Fournisseurs IA & Backends](providers-backends-matrix.md) · [Couverture Fonctionnelle `B1..B6` (`216/216`)](functional-matrix.md) (miroirs assainis sans chemin personnel ni secret).
- **Tests par extensions** — `make test-extensions` exécute les 32 suites réelles sur `23/23` crates Cargo + Vitest + Python/K8s/supply-chain (`unleash-web`, `unleash-model-router`, `unleash-guard-adapter`, `unleash-aifm-bootstrap`, `unleash-connectors`, `unleash-browser`, `unleash-process-host`, `unleash-tui`, `unleash-update`, `unleash-store`, `unleash-daemon` HA/K8s, `unleash-harness`, `unleash-gui-core`/`unleash-protocol`, `unleash-cli`, etc.) ; `./tools/e2e/run-demo-suite.sh` rejoue le catalogue Full HD 1080p (`56` parcours, `h264 High + AAC 48 kHz`, matrice `216/216` `B1..B6` zéro mock, vérifié par `python3 -B tools/e2e/verify_demo_campaign.py --expected-count 56`).
