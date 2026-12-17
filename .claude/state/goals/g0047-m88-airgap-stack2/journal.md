# Journal — g0047-m88-airgap-stack2 (Mandat Actif 88)

## 2026-12-17T06:42Z — Cadrage, inspection cluster & probe live Nemotron (lecture seule)

- Base : `dev == origin/dev == main == origin/main == f90d4a63ea1070205f10105300c2932ec68f927c` (`F_m86 = sha256:afc1f708…`, `0` tag `v*`).
- Prérequis cluster vérifiés sur DEV & QA (`source ~/homelab-k8s/env.sh`) :
  - `ovtp-local-llm` : `3/3 Running` (`0` restart) sur DEV et QA.
  - `ovpt-aifm-airgap` : `13/13 Running` sur DEV et QA (NetPol `allow-airgap-peers-to-engine-v1` autorise `unleash-airgap` → `engine-v1:8447`). Note partenaire (hors périmètre écriture) : `AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST=sha256:f0663157…` (ancien digest `sha-5297d17e`).
  - `ai-guard-airgap` : DEV `3/3 Running`, QA `5/5 Running`.
  - `unleash-airgap` : pré-provisionné sur DEV & QA (`PSS restricted`, `immutable-images=required`, `ovtp.io/stack=airgap`, `cm/ovtp-airgap-llm-config`, `cm/ovtp-identity-config`, `secret/ovtp-identity-oidc-secret`, `secret/ovtp-local-llm-client-tls`, `netpol/ovtp-airgap-baseline`, `secret/ovtp-registry-pull` DEV uniquement).
- Probe éphémère mTLS exécuté puis supprimé dans `dev/unleash-airgap` :
  - `api.openai.com`, `huggingface.co`, `engine-v1.ovpt-aifm:8447` (Stack 1) → **bloqués**.
  - `local-llm.ovtp-local-llm.svc.cluster.local:8443` → mTLS TLS 1.3 OK ; `GET /v1/models` retourne `nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` et `Qwen/Qwen3-Embedding-0.6B`.
  - Flux SSE réel de `llama-server` capture 4 écarts Rust à corriger en `RED → GREEN` (`BUG-M88-01..04`) : champ final `timings`, épuisement des tokens dans `reasoning_content` sans `chat_template_kwargs.enable_thinking: false`, absence de support `ProviderAuthentication::None` sur la sonde de génération distante (`self_hosted_private`), et clés TLS `*_path` au lieu de `*_file` dans `persistent_ui.rs:853-857`.

## 2026-12-17T06:59Z — Création du worktree dédié

- `git worktree add .claude/worktrees/g0047-m88-airgap -b feat/airgap-stack2-local-llm dev` → `feat/airgap-stack2-local-llm@f90d4a63`.
- Routage modèle : implémentation principale exécutée directement sur le coordinateur (modèle courant, changements ciblés et atomiques) ; revue indépendante lecture seule prévue via sous-agent `research` avant intégration.

## 2026-12-17T08:25Z — Portes locales 100 % vertes & contre-vérification indépendante PASS

- **Implémentation `RED → GREEN`** : `BUG-M88-01` (`decoder.rs`), `BUG-M88-02` (`enable_thinking: Option<bool>` + `chat_template_kwargs`), `BUG-M88-03` (`ProviderAuthentication::None` sur `self_hosted_private` pour `generation_probe`, aligné sur `connect`/`inventory`/`conversation`), `BUG-M88-04` (`persistent_ui.rs` `*_file`).
  - Oracle hérité mis à jour : `t_f012_015_remote_priced_probe_waits_for_a_placement_the_current_port_cannot_attest` (`crates/unleash-store/tests/t_f012_probe_preparation.rs`) utilise désormais `openai_chat_completions` `version: 2` (dialecte non qualifié, `v1` + `auth: none` sur `self_hosted_private` étant désormais qualifié par `BUG-M88-03`).
- **Overlays Kustomize** : `deploy/k8s/overlays/homelab-{dev,qa}-airgap/` (12 ressources chacun, tous `namespace: unleash-airgap`, parité stricte des 4 fichiers partagés, `k8s-app: kube-dns` 2/2 DEV & QA, CA privée uniquement, mTLS `0400` en RAM dans `unleashd` uniquement, `bootstrap-airgap-provider.sh` idempotent avec reprise partielle vérifiée `PARTIAL_RECOVERY_AND_IDEMPOTENCY=OK`). `kustomization.yaml` reste temporairement épinglé sur `F_m86` jusqu'au mono-build `container-image.yml` (`F_m88`, commit `C2`).
- **Contre-vérification indépendante** (`research` `3eeaec4f`, niveau `strong`/`inherit`) : 1re passe `FAIL` (P1 #1–#4, P2 #5–#10, P3 #11–#15) ; après correction complète + durcissement `P2 #10`, passe delta **`PASS`** (0 P0/P1/P2 ; P3 #11 defense-in-depth volontairement non modifié ; 4 ajustements mineurs P3 appliqués dans `tools/e2e/verify_k8s_unleash_airgap.py`).
- **Preuves locales réelles** :
  - `cargo fmt --all -- --check` + `rustfmt --edition 2024 --check` sur fichiers édités → **OK**.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → **OK** (`16.61s`).
  - `cargo test --workspace --all-features --locked --no-fail-fast --quiet` (`task-5545`) + relance des 8 cibles en échec (`7` TUI liées à `TERM=dumb` + `t_f012_probe_preparation`) avec `TERM=xterm-256color LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8` (`task-5610`) → **`2793 passed`, `0 failed`, `113 ignored`**.
  - `git diff --exit-code apps/gui-renderer/src/generated apps/gui-renderer/src/generated-gui` → **0 dérive `ts-rs`**.
  - `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked` → **OK** (`task-5382`).
  - `cargo deny check` → **OK** (`advisories ok, bans ok, licenses ok, sources ok`, `task-5382`).
  - `verify-airgap-llm-e2e.py --mode static-manifests` → **`[PASS] files=2 docs=24`** (`task-5415`).
  - `kubectl --context dev/qa apply --dry-run=server -k deploy/k8s/overlays/homelab-{dev,qa}-airgap` → **12/12 OK** (hash `unleash-airgap-config-4dbc26h4bh`).
  - `tools/test_container_hardening.py` → **14/14 OK** ; `tools/test_docs_and_examples.py` → **6/6 OK** ; `tools/design-package/validate.py .` → **0 errors** (1 warning `jsonschema` absent localement).
