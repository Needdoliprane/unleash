# OVPT Unleash V1 — Guide de Recette Express (« 10 Minutes Chrono »)

Guide prêt à l'emploi pour tester OVPT Unleash V1 en direct dans le navigateur sur les piles **Docker Compose locales**, **Kubernetes DEV** et **Kubernetes QA** sans jamais stocker de secret ni de chemin personnel dans le dépôt (`INV-052`).

> [!IMPORTANT]
> **Où lire les mots de passe hors Git (`chmod 0600`)** : chaque environnement possède des mots de passe strictement distincts (`Local ≠ DEV ≠ QA`), stockés hors Git dans :
> - Local : `../ovtp-ops/.state/clients/unleash/handoff.json` (ou `$OVTP_OPS_ROOT/.state/clients/unleash/handoff.json`)
> - K8s DEV : `../ovtp-ops/.state/k8s-dev/clients/unleash/handoff.json`
> - K8s QA : `../ovtp-ops/.state/k8s-qa/clients/unleash/handoff.json`
> - Fiche consolidée locale ignorée par Git (`QUICK_TEST.local.md`, `0600`) : `python3 -B tools/e2e/generate_quick_test_doc.py`

---

## 1. Tableau des URLs Live (Local, K8s DEV, K8s QA & Services Partenaires)

| Environnement | Service / Surface | URL exacte | Réseau / Certificat CA & notes |
| :--- | :--- | :--- | :--- |
| **Poste local (`make quickstart`)** | Web UI autonome (`auth_mode = none`) | `http://127.0.0.1:7432/#unleash_launch=…` | Jeton 256 bits `0600` (`OPUS-024`) dans `$(DATA_ROOT)/runtime/unleash-web.launch-token` · TUI via `make up-tui` |
| **Docker Compose autonome** | `unleash-local` (SQLite sans IdP) | `http://127.0.0.1:17433` | `make up-web-docker` ([`compose.local.yaml`](../deploy/web/compose.local.yaml), `unleashd` en `network_mode: none`) |
| **Docker Compose OIDC (`:17432`)** | **Principale** (Supervision & Individuel) | `https://unleash.ovpt.localhost:17432` | `unleashd` isolé `network_mode: none` · Certificat feuille `/tmp/unleash-e2e-certs/proxy.crt` |
| **Docker Compose OIDC (`:17434`)** | **Entreprise A** (*Astérive Instruments*) | `https://unleash-a.ovpt.localhost:17434` | `unleashd-a` dédié + ledger SQLite A isolé (`INV-032`) |
| **Docker Compose OIDC (`:17435`)** | **Entreprise B** (*Béryl Conseil*) | `https://unleash-b.ovpt.localhost:17435` | `unleashd-b` dédié + ledger SQLite B isolé (`INV-032`) |
| **Docker Local — Keycloak** | OIDC public (realm `unleash`) / Admin | `https://sso.ovpt.test:18440/realms/unleash` · `https://sso.ovpt.test:18441/admin/` | CA publique `../ovtp-ops/.state/public/ca.crt` (Admin loopback uniquement) |
| **Docker Local — Scribe** | OVPT Scribe local (raccourci `#doc/<id>`) | `https://localhost:18447` | CA publique `../ovtp-ops/.state/public/ca.crt` |
| **K8s DEV (`--context dev`)** | **Unleash Web DEV** | `https://unleash.dev.k8s.home.arpa` | MetalLB `192.168.1.215` · CA `~/homelab-k8s/config/dev/ca/homelab-dev-ca.crt` · `ns/unleash` |
| **K8s DEV (`--context dev`)** | **Unleash Airgap DEV (Stack 2)** | `https://unleash-airgap.dev.k8s.home.arpa` | MetalLB `192.168.1.215` · `ns/unleash-airgap` · `0` egress Internet · `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` mTLS |
| **K8s DEV (`--context dev`)** | Keycloak DEV (realm `unleash`) / Admin | `https://sso.dev.k8s.home.arpa/realms/unleash` · `https://sso-admin.dev.k8s.home.arpa/admin/` | Parité stricte d'issuer navigateur = pod (`ovtp-identity`) |
| **K8s DEV (`--context dev`)** | Scribe DEV / AI-Guard UI Proxy DEV | `https://scribe.dev.k8s.home.arpa` · `https://ws-ai-guard.dev.k8s.home.arpa` | Origine proxy UI dédiée `OPUS-033` ≠ `https://ai-guard.dev.k8s.home.arpa` |
| **K8s DEV (`--context dev`)** | VictoriaLogs DEV (logs NDJSON) | `http://127.0.0.1:9428/select/vmui/` *(via port-forward)* | `ClusterIP` interne `svc/victoria-logs.ovtp-logging.svc.cluster.local:9428` (0 exposition LAN) |
| **K8s QA (`--context qa`)** | **Unleash Web QA** | `https://unleash.qa.k8s.home.arpa` | MetalLB `192.168.1.230` · CA `~/homelab-k8s/config/qa/ca/homelab-qa-ca.crt` · `ns/unleash` · `DEV == QA` |
| **K8s QA (`--context qa`)** | **Unleash Airgap QA (Stack 2)** | `https://unleash-airgap.qa.k8s.home.arpa` | MetalLB `192.168.1.230` · `ns/unleash-airgap` · `0` egress Internet · `DEV == QA` · `0` secret de tirage |
| **K8s QA (`--context qa`)** | Keycloak QA (realm `unleash`) / Admin | `https://sso.qa.k8s.home.arpa/realms/unleash` · `https://sso-admin.qa.k8s.home.arpa/admin/` | CNPG HA 2 instances (`keycloak-pg`) + Keycloak 2 réplicas |
| **K8s QA (`--context qa`)** | Scribe QA / AI-Guard UI Proxy QA | `https://scribe.qa.k8s.home.arpa` · `https://ws-ai-guard.qa.k8s.home.arpa` | Origine proxy UI dédiée `OPUS-033` ≠ `https://ai-guard.qa.k8s.home.arpa` |
| **K8s QA (`--context qa`)** | VictoriaLogs QA (logs NDJSON) | `http://127.0.0.1:9428/select/vmui/` *(via port-forward)* | `ClusterIP` interne `svc/victoria-logs.ovtp-logging.svc.cluster.local:9428` (`ns=unleash` 100 % JSON) |

### Prérequis navigateur (`/etc/hosts` & port-forward VictoriaLogs)

```text
# /etc/hosts (résolution locale + homelab DEV / QA)
127.0.0.1      sso.ovpt.test unleash.ovpt.localhost unleash-a.ovpt.localhost unleash-b.ovpt.localhost
192.168.1.215  unleash.dev.k8s.home.arpa unleash-airgap.dev.k8s.home.arpa sso.dev.k8s.home.arpa scribe.dev.k8s.home.arpa ws-ai-guard.dev.k8s.home.arpa
192.168.1.230  unleash.qa.k8s.home.arpa unleash-airgap.qa.k8s.home.arpa sso.qa.k8s.home.arpa scribe.qa.k8s.home.arpa ws-ai-guard.qa.k8s.home.arpa
```

```sh
# Ouvrir VictoriaLogs QA (ou remplacer --context qa par --context dev)
source ~/homelab-k8s/env.sh && kubectl --context qa -n ovtp-logging port-forward svc/victoria-logs 9428:9428
# Puis ouvrir : http://127.0.0.1:9428/select/vmui/ et filtrer `namespace:unleash`
```

---

## 2. Cartographie des Comptes de Test, Rôles & Workspaces (Zéro Secret)

### 2.1 Comptes du realm Keycloak `unleash` (`../ovtp-ops/.state/{,k8s-dev/,k8s-qa/}clients/unleash/handoff.json`)

| Groupe / Tenant | Identifiants | Rôles client `unleash-web` | Accès Local Compose (`:17432` / `:17434` / `:17435`) | Accès K8s DEV & QA |
| :--- | :--- | :--- | :--- | :--- |
| **Admin plateforme** | `admin` | `unleash-operator`, `unleash-admin`, `unleash-entreprise-a`, `unleash-entreprise-b` | **Autorisé** sur `:17432`, `:17434` et `:17435` | **Autorisé** (opérateur complet) |
| **Entreprise A** *(Astérive Instruments)* | `admin-entreprise-a`, `user1-a` (éditeur), `user3-a` (opérateur) | `unleash-operator`, `unleash-entreprise-a` (+ `unleash-org-admin` / `unleash-editor`) | **`:17434` OK** · `:17435` **REFUSÉ `403`** | **Autorisé** (`unleash-operator`) |
| **Entreprise A — Relecteur / Lecteur (`OPUS-003`)** | `user2-a` (relecteur), `user4-a` (lecteur) | `unleash-viewer`, `unleash-entreprise-a` (+ `unleash-reviewer` / `unleash-reader`, **jamais** `unleash-operator`) | Fail-closed lecture seule / **`403`** sur mutations & `:17435` | **`403 Forbidden`** (DEV/QA exigent `unleash-operator`) |
| **Entreprise A — Restreint** | `user5-a` | `unleash-viewer` seul | **`403 Forbidden`** partout (0 cookie session) | **`403 Forbidden`** (0 cookie session) |
| **Entreprise B** *(Béryl Conseil)* | `admin-entreprise-b`, `user1-b` (éditeur), `user3-b` (opérateur) | `unleash-operator`, `unleash-entreprise-b` (+ `unleash-org-admin` / `unleash-editor`) | **`:17435` OK** · `:17434` **REFUSÉ `403`** | **Autorisé** (`unleash-operator`) |
| **Entreprise B — Relecteur / Lecteur (`OPUS-003`)** | `user2-b` (relecteur), `user4-b` (lecteur) | `unleash-viewer`, `unleash-entreprise-b` (+ `unleash-reviewer` / `unleash-reader`, **jamais** `unleash-operator`) | Fail-closed lecture seule / **`403`** sur mutations & `:17434` | **`403 Forbidden`** (DEV/QA exigent `unleash-operator`) |
| **Entreprise B — Restreint** | `user5-b` | `unleash-viewer` seul | **`403 Forbidden`** partout (0 cookie session) | **`403 Forbidden`** (0 cookie session) |
| **Individuel** | `user1`..`user4` | `unleash-operator` seul | **`:17432` OK** · `:17434` & `:17435` **REFUSÉ `403`** | **Autorisé** (`unleash-operator`) |
| **Individuel — Restreint** | `user5` | `unleash-viewer` seul | **`403 Forbidden`** partout (0 cookie session) | **`403 Forbidden`** (0 cookie session) |
| **Comptes automatisés CI/E2E** | `unleash-operator` / `unleash-viewer` | `["unleash-operator"]` / `[]` | Préservés pour `run_ovtp_ops_e2e.py` | Préservés pour `verify_k8s_unleash.py` (Check 05 / Check 06) |

### 2.2 Cartographie Workspaces Métier (`ovpt.workspaces.v1` — `groups` vs `affectation`)

Le realm `unleash` (ainsi que `aifm`, `hector`, `scribe`) embarque les mappers `ovpt-groups-mapper` (`groups`) et `ovpt-affectation-mapper` (`affectation`, édition verrouillée `admin` `PNC-3`). `unleash-web` résout par défaut `workspace_claim_paths = ["groups", "affectation"]` ([`docs/web-and-oidc.md`](web-and-oidc.md)) :

| Organisation | Mode de mapping IdP | Workspaces exposés & étanchéité | Comptes de référence transverses (`$OVTP_OPS_ROOT/.state/{,k8s-dev/,k8s-qa/}clients/{aifm,hector}/handoff.json`) |
| :--- | :--- | :--- | :--- |
| **Entreprise A** *(Astérive)* | Claim OIDC `groups` (filtre anti-bruit `VPN_*` / `Printers_*`) | `Commun` (`public`, lecture tous membres) + `/ovpt/entreprise-a/ws-rh` & `/ovpt/entreprise-a/ws-rd` **étanches** vis-à-vis de `/ovpt/entreprise-a/ws-finance` (`403`) | `ent-a-ws-multi` (`ws-rh` + `ws-rd`, sans `ws-finance`) · `ent-a-ws-finance` (`ws-finance` seul) |
| **Entreprise B** *(Béryl)* | Attribut OIDC `affectation` (`0` claim `groups`) | `Commun` (`public`) + `RH-B`, `Operations-B` **étanches** vis-à-vis de `Direction-B` (`403`) | `ent-b-ws-multi` (`["RH-B", "Operations-B"]`) · `ent-b-ws-direction` (`["Direction-B"]`) |

---

## 3. Les 5 Parcours Navigateur « 10 Minutes Chrono »

> **Catalogue vidéo 1080p complet (`56/56` vidéos, `h264 High + AAC 48 kHz`)** : sur le poste de démo, ouvrir `$UNLEASH_DEMO_DIR/SHOWCASE.html`, `$UNLEASH_DEMO_DIR/gallery.html` ou `$UNLEASH_DEMO_DIR/INDEX.md` (les slugs exacts ci-dessous correspondent 1:1 aux dossiers `<slug>/demo.mp4` et aux specs Playwright liées dans `apps/gui-renderer/e2e/demos/`).

### Parcours 1 (~2 min) — Quickstart Local & Parité Triple-Client (`CLI` + `TUI` + `Web UI`)
1. Lancer `make doctor && make quickstart` (ou ouvrir l'instance locale existante) et ouvrir le lien `http://127.0.0.1:7432/#unleash_launch=…` affiché dans le terminal (vérifier `OPUS-024` : sans jeton, une session loopback anonyme est refusée `401`).
2. Ouvrir dans un second terminal `make up-tui` (parité complète des 10 espaces Ratatui) et vérifier que le projet amorcé est identique en TUI et en Web UI.
3. Dans un terminal, créer un projet en CLI (`unleash --socket "${DATA_ROOT:-$HOME/.unleash-dev}/runtime/rdv/daemon.sock" project create --name "Recette Louis"`) : le projet apparaît **en temps réel via SSE sans `F5`** dans la Web UI, puis survit à `F5`.
4. **Vidéos 1080p correspondantes** (`$UNLEASH_DEMO_DIR/INDEX.md`) :
   - Slug `level-1-simple-prise-en-main` (`23.8 s`) — spec [`level-1-simple-prise-en-main.spec.ts`](../apps/gui-renderer/e2e/demos/level-1-simple-prise-en-main.spec.ts)
   - Slug `37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet` (`47.5 s`) — spec [`37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet.spec.ts`](../apps/gui-renderer/e2e/demos/37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet.spec.ts)
   - Slug `42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519` (`33.7 s`) — spec [`42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519.spec.ts`](../apps/gui-renderer/e2e/demos/42-m58-parite-triple-client-cli-tui-web-connecteurs-budgets-et-supply-chain-ed25519.spec.ts)

### Parcours 2 (~2 min) — K8s QA Live, SSO Keycloak 26.8.2, RBAC `403` & Isolation Multi-Orgs / QA↔DEV
1. Ouvrir `https://unleash.qa.k8s.home.arpa` → redirection Keycloak PKCE `S256` (`https://sso.qa.k8s.home.arpa/realms/unleash`) → se connecter en `admin` (mot de passe depuis `../ovtp-ops/.state/k8s-qa/clients/unleash/handoff.json`).
2. Créer un projet témoin, rafraîchir (`F5`), vérifier *Paramètres → Accès distant* (`Connexion unique d'entreprise (SSO)`, `Flux temps réel : Synchronisé`), puis ouvrir `https://unleash.dev.k8s.home.arpa` dans le même navigateur : la session QA n'est **jamais** reconnue sur DEV (`401` / redirection SSO DEV).
3. En fenêtre privée, tenter `user5` (ou `user5-a`) sur `https://unleash.qa.k8s.home.arpa` : **refus fail-closed `403 Forbidden`**, aucun cookie `__Host-unleash_session` émis.
4. En Compose local (`python3 -B tools/e2e/setup_quick_test_pack.py`), vérifier l'isolation stricte : `user1-a` accède à `:17434` (projets *Astérive*) mais reçoit `403` sur `:17435` (*Béryl*), et inversement pour `user1-b`.
5. **Vidéos 1080p correspondantes** (`$UNLEASH_DEMO_DIR/INDEX.md`) :
   - Slug `20-kubernetes-qa-live-sso-keycloak-et-survie-cluster` (`20.6 s`, live `F_m86`) — spec [`20-kubernetes-qa-live-sso-keycloak-et-survie-cluster.spec.ts`](../apps/gui-renderer/e2e/demos/20-kubernetes-qa-live-sso-keycloak-et-survie-cluster.spec.ts)
   - Slug `51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa` (`17.2 s`, `OPUS-031 U1/U2` + `DEV == QA` `F_m86`) — spec [`51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa.spec.ts`](../apps/gui-renderer/e2e/demos/51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa.spec.ts)
   - Slug `10-ledger-audit-et-isolation-web` (`18.4 s`) — spec [`10-ledger-audit-et-isolation-web.spec.ts`](../apps/gui-renderer/e2e/demos/10-ledger-audit-et-isolation-web.spec.ts)
   - Slug `35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live` (`17.5 s`) — spec [`35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live.spec.ts`](../apps/gui-renderer/e2e/demos/35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live.spec.ts)

### Parcours 3 (~2 min) — Workflows v1.2 (`for_each`), Aide IA & Souveraineté `model_policy=forbidden` (`F019`)
1. Ouvrir **Workflows**, choisir un preset (ou construire des étapes `choice` / `parallel` / `for_each`), cliquer **Simuler (Dry-Run)** puis **Publier** et **Démarrer** : observer l'avancement temps réel dans le graphe SVG + barre de progression + mise en pause / reprise sans doublon (`ASTRA-023`/`035`).
2. Introduire une erreur de validation volontaire et cliquer **Expliquer & corriger l'erreur** : vérifier le bandeau *Protection Zéro-Secret active*, l'explication en français et le diff proposé avant application explicite.
3. Ouvrir **Automatisations (`F019`)** et lancer un rejeu `template.reconcile-csv` (`model_policy=forbidden`) : vérifier le badge *Sans modèle (déterministe)* et `0` appel LLM consommé (et vérifier `local_only` sans repli cloud dans *Paramètres → Modèles IA*).
4. **Vidéos 1080p correspondantes** (`$UNLEASH_DEMO_DIR/INDEX.md`) :
   - Slug `level-4-stress-25-steps-config-enfer` (`92.7 s`, **Top 3**, sans `pauseRunId`) — spec [`level-4-stress-25-steps-config-enfer.spec.ts`](../apps/gui-renderer/e2e/demos/level-4-stress-25-steps-config-enfer.spec.ts)
   - Slug `18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live` (`67.0 s`, **Top 3**) — spec [`18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live.spec.ts`](../apps/gui-renderer/e2e/demos/18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live.spec.ts)
   - Slug `49-m86-providers-manuels-openai-anthropic-openrouter-et-panne` (`70.4 s`, **Top 3**, `0` profil → OpenAI/Anthropic/OpenRouter `401`/Ollama) — spec [`49-m86-providers-manuels-openai-anthropic-openrouter-et-panne.spec.ts`](../apps/gui-renderer/e2e/demos/49-m86-providers-manuels-openai-anthropic-openrouter-et-panne.spec.ts)
   - Slug `level-2-intermediaire-quotidien` (`43.2 s`) — spec [`level-2-intermediaire-quotidien.spec.ts`](../apps/gui-renderer/e2e/demos/level-2-intermediaire-quotidien.spec.ts)
   - Slug `04-automations-supervisees-f019` (`30.1 s`) — spec [`04-automations-supervisees-f019.spec.ts`](../apps/gui-renderer/e2e/demos/04-automations-supervisees-f019.spec.ts)
   - Slug `24-souverainete-local-pro-et-politique-forbidden-sans-nuage` (`18.8 s`) — spec [`24-souverainete-local-pro-et-politique-forbidden-sans-nuage.spec.ts`](../apps/gui-renderer/e2e/demos/24-souverainete-local-pro-et-politique-forbidden-sans-nuage.spec.ts)

### Parcours 4 (~2 min) — Agents `N+2 / N+1 / N`, Terminal PTY (`F010`) & Réconciliation Git Worktree (`INV-027`)
1. Dans **Atelier Compétences**, créer un rôle canonique guidé (`Niveau hiérarchique : N+2 · Stratégie`, compétence associée sans UUID brut), puis dans **Agents**, inspecter l'arbre `N+2 → N+1 → N`, la jauge d'admission globale `5/50` (`INV-035`) et l'inspecteur de rôle lisible.
2. Ouvrir **Terminaux**, acquérir un bail PTY (`unleash-process-host`), exécuter une commande shell interactive, vérifier la sortie propre (zéro séquence ANSI parasite dans l'aperçu texte) et la survie après `F5`.
3. Ouvrir **Espaces de travail**, inspecter un diff Git CodeMirror sur un worktree actif, vérifier le flux `Préparer l'intégration → Publier l'intégration` et la section `Actions à réconcilier` (toute issue inconnue `INV-027` exige réconciliation explicite sans retry automatique).
4. **Vidéos 1080p correspondantes** (`$UNLEASH_DEMO_DIR/INDEX.md`) :
   - Slug `47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e` (`35.8 s`) — spec [`47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e.spec.ts`](../apps/gui-renderer/e2e/demos/47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e.spec.ts)
   - Slug `40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets` (`51.7 s`) — spec [`40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets.spec.ts`](../apps/gui-renderer/e2e/demos/40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets.spec.ts)
   - Slug `43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation` (`34.2 s`) — spec [`43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation.spec.ts`](../apps/gui-renderer/e2e/demos/43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation.spec.ts)
   - Slug `39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover` (`52.1 s`) — spec [`39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover.spec.ts`](../apps/gui-renderer/e2e/demos/39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover.spec.ts)

### Parcours 5 (~2 min) — HA Sessions `ASTRA-143/144`, Intégrité `persist-sync` `ASTRA-135`, Confinement AI-Guard & VictoriaLogs
1. Dans **Paramètres → Sauvegardes**, déclencher une sauvegarde (`RequestBackup`), cliquer **Valider l'intégrité** (`ValidateBackup` SHA-256) et vérifier les badges `Manifeste validé` et `Lignée : Courante` (`ASTRA-135` vérifie chaque objet catalogue avant publication `COMPLETE.json`).
2. Cliquer **Se déconnecter** (`POST /api/v1/auth/logout`) : observer la notice de confirmation (`ASTRA-144`), vérifier le rejet `401` immédiat sur réutilisation de l'ancien cookie ; en topologie HA multi-réplicas (`Demo 48`), une panne du registre partagé bloque toute route normale en `503` fail-closed (`ASTRA-143`) tout en permettant un logout local honnête avec alerte `.remote-auth-alert` et vidange automatique dès rétablissement (`ASTRA-144`).
3. Vérifier le confinement d'atelier persistant derrière le proxy AI-Guard (`https://ws-ai-guard.qa.k8s.home.arpa`, origine isolée `OPUS-033`, signature HMAC v2 `ASTRA-075`, badge humain `Workspace : <nom>`, coupure `403` cross-workspace) et ouvrir VictoriaLogs QA (`http://127.0.0.1:9428/select/vmui/` avec filtre `namespace:unleash`) pour confirmer **100 % NDJSON valide et 0 secret**.
4. **Vidéos 1080p correspondantes** (`$UNLEASH_DEMO_DIR/INDEX.md`) :
   - Slug `50-m86-res014-rejeu-normalisation-wal-et-crash-restore` (`37.2 s`, `RES-014` WAL reopen + `RestoreBackup` `read_only_recovery`) — spec [`50-m86-res014-rejeu-normalisation-wal-et-crash-restore.spec.ts`](../apps/gui-renderer/e2e/demos/50-m86-res014-rejeu-normalisation-wal-et-crash-restore.spec.ts)
   - Slug `48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36` (`28.8 s`) — spec [`48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36.spec.ts`](../apps/gui-renderer/e2e/demos/48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36.spec.ts)
   - Slug `12-worker-persistant-ui-confine-proxy-aiguard` (`20.4 s`) — spec [`12-worker-persistant-ui-confine-proxy-aiguard.spec.ts`](../apps/gui-renderer/e2e/demos/12-worker-persistant-ui-confine-proxy-aiguard.spec.ts)
   - Slug `22-workspaces-metier-moindre-privilege-m55` (`18.4 s`) — spec [`22-workspaces-metier-moindre-privilege-m55.spec.ts`](../apps/gui-renderer/e2e/demos/22-workspaces-metier-moindre-privilege-m55.spec.ts)
   - Slug `34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14` (`25.8 s`) — spec [`34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14.spec.ts`](../apps/gui-renderer/e2e/demos/34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14.spec.ts)

---

## 4. Top 3 des Vidéos Phares à Regarder en Premier (M86)

1. **`49-m86-providers-manuels-openai-anthropic-openrouter-et-panne/demo.mp4`** (`70.4 s`) — `0` profil → OpenAI `gpt-4o-mini` → Anthropic `claude-haiku-4-5-20251001` → OpenRouter `401` réel → bascule Ollama `smollm2:135m` + `F5`.
2. **`level-4-stress-25-steps-config-enfer/demo.mp4`** (`92.7 s`) — Construction manuelle en direct de 25→26 étapes (`parallel`/`choice`/`for_each`/`after_batch`), `CreateRun.inputs` (`BUG-M86-02`), exécution live `26/26` à `100 %`.
3. **`18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live/demo.mp4`** (`67.0 s`) — OpenAI → Anthropic → `⌘K` → workflow SSE live → PTY live → Git Diff CodeMirror → rapport ledger + `F5` *(en binôme avec `20` `20.6 s` `F_m86`, `50` `37.2 s`, `51` `17.2 s` `F_m86` et `HIGHLIGHT_REEL_1080p.mp4` `206.0 s` / `26` clips)*.

Voir aussi :
- [Rapport Exécutif V1 Sign-Off](V1-SIGN-OFF-REPORT.md)
- [Matrice de Clôture Croisée Audits Opus 5.5 + Astra 6.3](audit-closure-matrix.md)
- [Guide Quickstart (démarrage local 5 min)](quickstart.md)
