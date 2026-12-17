# g0047-m88-airgap-stack2 — Mandat Actif 88 : Stack 2 « Airgap B2B » 100 % Isolée (`unleash-airgap` DEV & QA, `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB`)

- Statut : in_progress
- Demandé : 2026-12-17T06:42:02Z par l'utilisateur ; outil : Antigravity (`/goal /boost`)
- Branche : `feat/airgap-stack2-local-llm` ; base : `dev@f90d4a63ea1070205f10105300c2932ec68f927c`
- Worktree : `.claude/worktrees/g0047-m88-airgap`
- Périmètre exclusif : `/Volumes/personal_folder/Unleash` et namespace Kubernetes `unleash-airgap` (DEV & QA). Zéro écriture croisée (`ovtp-ops`, `ovpt-aifm`, `ai-guard`, `ovpt-hector`), zéro modification/impact sur la Stack 1 Cloud (`namespace: unleash`), zéro secret exposé, zéro tag `v*` sans accord explicite de Louis.
- Références normatives (lecture seule) : `ovtp-ops/docs/airgap-local-llm-contract.md` (`ovpt.airgap-llm.v1`, `ARB-1..ARB-7`), skill `ovtp-ops-platform`, `ovtp-ops/HANDOFF.md` §55.

## Critères de terminé (Mandat 88 §2D & §3)

- [x] **Compatibilité Rust `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` / `llama.cpp` / mTLS (`RED → GREEN`)** :
  - `BUG-M88-01` : accepter les champs optionnels `llama.cpp` (`timings`, `id_slot`, `prompt_progress`) sur `Chunk` dans `crates/unleash-model-router/src/conversation_transport/decoder.rs` tout en conservant `#[serde(deny_unknown_fields)]` et le rejet de `tool_calls` sur le flux textuel.
  - `BUG-M88-02` : ajouter l'option fermée `enable_thinking: Option<bool>` (omise par défaut, refusée fail-closed hors `openai_chat_completions` ou sur `external_cloud`) pour transmettre `chat_template_kwargs: {"enable_thinking": ...}` dans les sondes de génération (`remote_probe_body_with_thinking`) et les conversations (`FrozenRemoteConversationRequest::with_enable_thinking`).
  - `BUG-M88-03` : supporter `ProviderAuthentication::None` sur `self_hosted_private` (mTLS sans clé API) dans la sonde de génération distante (`unleash-protocol`, `unleash-store`, `unleash-model-router`, `unleash-daemon`), aligné sur `inventory_transport` et `conversation_transport` (`external_cloud` reste refusé fail-closed).
  - `BUG-M88-04` : corriger les noms de clés TLS `ca_cert_file` / `client_cert_file` / `client_key_file` dans `crates/unleash-cli/src/persistent_ui.rs` pour les ateliers persistants confinés avec `UNLEASH_C14_RELAY_URL` + `UNLEASH_MTLS_DIR`.
- [ ] **Overlays Kustomize dédiés `homelab-dev-airgap` & `homelab-qa-airgap`** :
  - Ciblent exclusivement `namespace: unleash-airgap` (`https://unleash-airgap.{dev,qa}.k8s.home.arpa`).
  - CA privée uniquement (sans fusion des racines publiques), `Secret/ovtp-local-llm-client-tls` stagé en tmpfs RAM `0400` dans `unleashd` uniquement (jamais monté dans `unleash-web`), pré-configuration idempotente du profil `nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` (zéro secret dans le JSON), `UNLEASH_C14_RELAY_URL=https://engine-v1.ovpt-aifm-airgap.svc.cluster.local:8447`, `0` CIDR `0.0.0.0/0` ou `::/0`, `0` `imagePullSecrets` en QA.
  - Validation `verify-airgap-llm-e2e.py --mode static-manifests` PASS sur DEV & QA + tests unitaires Python durcis.
- [ ] **Portes locales & CI NAS + Mono-Build OCI `ASTRA-120` (`DEV == QA`, `0C/0H`)** :
  - `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`, `cargo deny check`, tests Python `tools/`, `validate.py`, `generate_sbom.py --check-spdx --check`.
  - Préservation des 8 invariants `CI_RUNS_ON` (`0` modification `.github/workflows/`), index OCI unique `F_m88` `0C/0H` fixable Docker Scout, miroité bit-à-bit sur Harbor DEV.
- [ ] **Qualification Live DEV & QA (`unleash-airgap`) + Non-régression Stack 1 Cloud (`unleash`)** :
  - OIDC PKCE `S256` (`unleash-airgap.{dev,qa}.k8s.home.arpa`), RBAC `403`, isolation cross-stack des cookies (`unleash-airgap` ≠ `unleash`), logs NDJSON `100 %` (`0` secret).
  - Preuve live `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` (mTLS `ovtp-local-llm:8443`) : inventaire `/v1/models`, sonde `generation_probe`, conversation streaming + workflow multi-étapes (génération + étape déterministe/outil), latence et tokens consignés, isolation egress (`api.openai.com`, `huggingface.co`, `openrouter.ai`, `engine-v1.ovpt-aifm:8447` bloqués).
  - Contrôle corrélé `ovpt-aifm-airgap ↔ ai-guard-airgap ↔ unleash-airgap` (digests réels, NetPols, escalade honnête si un digest partenaire comme `AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST` reste ancien).
  - Non-régression complète sur Stack 1 Cloud DEV & QA (`namespace: unleash` intact, `F_m86`, `0` restart).
- [ ] **Documentation, revue indépendante, merge `dev` → `main` & nettoyage Git** :
  - Mise à jour `deploy/k8s/README.md`, `README.md`, `docs/deployment.md`, `docs/providers.md`, `docs/QUICK_TEST_V1.md`, `HANDOFF.md`, `.claude/state/current-state.md`.
  - Revue lecture seule indépendante (`research`).
  - PR → `dev` (`--delete-branch`), promotion `--ff-only` `dev → main`, suppression branche locale + worktree + `git fetch --prune`, `0` tag `v*`.
