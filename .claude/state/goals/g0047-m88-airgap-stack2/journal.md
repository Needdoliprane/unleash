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

## 2026-12-17T09:52Z — Mono-build OCI `F_m88` (`6/6`), miroir Harbor DEV & qualification live DEV 100 % PASS

- **Commit `C1` (`724c3c4b95e27f538f1f089e7ee70eec2cf1fa34`)** : run `50010238925` annulé à 6 min après interception d'un échec dans `Dossier de conception` (`tools/design-package` `56/56 OK`, `tools` `99/100` — le repli sans `PyYAML` dans `tools/test_container_hardening.py:752` lisait un commentaire YAML).
- **Commit `C1b` (`ad24e5350fb86c08cbbfd14e0d6ebf70f97e48a4`)** : filtrage des commentaires YAML + contrôle des 6 montages interdits dans le repli sans `PyYAML` (vérifié localement avec et sans `PyYAML`).
- **Mono-build OCI `ASTRA-120` (`container-image.yml`, run `50011607231` sur `ad24e535`)** : **`6/6 success`** (`Dossier de conception` `36s`, `cargo-deny` `1m05s`, `GUI Renderer` `4m14s`, `Rust (ubuntu-latest)` `29m45s`, `Rust (macos-latest)` `54m11s`, `Container Image` `6m26s`).
  - **`F_m88` (index OCI)** : `sha256:fc27f0ffbf9d61782db14efa0ac65fbb2710c71a7f9d288dddca6da5a78c96ef` (`sha-ad24e535`, `dev-ad24e535` sur GHCR & Docker Hub `docker.io/dolicorp/unleash`).
  - **`M_m88` (manifeste `linux/amd64` scanné)** : `sha256:129211f0a6725c463a15d534e0e1195cc924764746a692e75391a91b2cb009eb`.
  - **Attestation SBOM SPDX + SLSA v1 `mode=max`** : `sha256:29fa206587219dbef413c7a82717afc1190218580e3accc4eb732005cee84c0b` (80 paquets).
  - **Docker Scout (pré-promotion sur `M_m88`)** : **`PASS` (`0C / 0H / 0M / 0L` fixable)** · reçu `oci-promotion-receipt-50011607231-1` (Artifact ID `17100896895`).
- **Miroir bit-à-bit Harbor DEV** (`skopeo copy --all --preserve-digests`) : `registry.k8s.home.arpa/dev/unleash:sha-ad24e535` → **`HARBOR_PARITY=OK`** (`sha256:fc27f0ff…`).
- **Ajustement manifeste DEV/QA (`C2`)** : retrait de `chmod` sur le point de montage `emptyDir` `/run/unleashd/llm-tls` dans `init-unleashd-llm-tls` (point de montage `root:1000` avec `fsGroup: 1000`, non modifiable par UID 1000 ; les 3 fichiers copiés restent en mode `0400` via `umask 077` + `chmod 0400`, aligné sur `init-unleash-web-secrets`). `verify-airgap-llm-e2e.py --mode static-manifests` → **`[PASS] files=2 docs=24`** ; `test_container_hardening.py` OK avec et sans `PyYAML` ; `kubectl apply --dry-run=server` 12/12 DEV & QA.
- **Qualification live DEV `unleash-airgap` (`verify_k8s_unleash_airgap.py --env dev`, 43 s)** : **`ALL CHECKS PASSED`** :
  - Pod `unleash-5b74576f84-gz5kw` `2/2 Running` (`0` restart), `imageID = sha256:fc27f0ff…`, `mTLS=0400`, `CA=private-only`, `Certificate/unleash-web-tls Ready`, `PVC/unleash-data Bound truenas-nfs-dev`.
  - OIDC PKCE `S256` (`https://unleash-airgap.dev.k8s.home.arpa`), RBAC `unleash-viewer` `403`, isolation cookie cross-stack (`authenticated=false` / `401` sur `unleash.dev.k8s.home.arpa`), `4/4` CSRF/Origin `403`, SSE `106 ms`, NFS `gen-001797501037596-1-000003`.
  - **Nemotron mTLS (`nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB`)** : `validate=OK`, `inventory=795 ms`, `gen_probe=888 ms`, conversation streaming `acf4ad65` `turn_latency_ms=925 ms` (`in=28`, `out=11`, JSON strict `{"status":"ok","stack":"airgap"}`).
  - **Workflow multi-étapes** (contrôle distinct de la génération Check 06) : `airgap_wf_2b639635` (`run=8b8b196a`, `state=succeeded`, `steps=3`, `model_policy=forbidden`).
  - **Isolation egress & mTLS `TLSv1.3` + `tool_calls`** : `6/6` bloqués (`api.openai.com:443`, `huggingface.co:443`, `openrouter.ai:443`, `engine-v1.ovpt-aifm:8447`, `unleash-web.unleash:7432`, `local_llm_no_client_cert -> HTTP_400`), `engine-v1.ovpt-aifm-airgap:8447 OPEN`, `TLSv1.3`, `tool_calls` `get_time({"city":"Paris"})` (`in=65`, `out=15`).
  - **Logout & logs** : `Clear-Site-Data`, ancien cookie rejeté (`401`), NDJSON `unleashd=37`, `unleash-web=74`, `invalid=0`, `leaks=0`.
  - **Non-régression Stack 1 Cloud DEV** : `unleash-7498f45b89-4c4mj`, `F_m86 = sha256:afc1f708…`, `restarts=0`, HTTPS 200.
  - **Partenaires airgap DEV** : `ovtp-local-llm` (`2` pods Running), `ovpt-aifm-airgap` (`13` pods Running ; note hors périmètre : `AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST=sha256:f0663157…` sur `engine-v1` et `c12-orchestrator`), `ai-guard-airgap` (`3` pods Running).

## 2026-12-17T11:18Z — Merge PR #16, qualification live QA 100 % PASS (`--compare-dev`) & clôture

- **Commit `C2` (`f4b039ed6a985a24925af4150a0260042f9695ad`) & PR #16** (`https://github.com/Needdoliprane/unleash/pull/16`) :
  - Run CI `50025417030` : **`5/5 success` tentative 1** (`Dossier` `34s`, `cargo-deny` `50s`, `GUI Renderer` `3m10s`, `Rust (ubuntu-latest)` `27m48s`, `Rust (macos-latest)` `1h09m51s`).
  - Fusionnée dans `dev@24fed7623eeace2825703435f1b1767247279bb1` (`--merge --delete-branch`, branche distante `feat/airgap-stack2-local-llm` supprimée).
  - `git diff --exit-code ad24e535 24fed762 -- Dockerfile .dockerignore skill.schema.json Cargo.* rust-toolchain.toml crates/ apps/gui-renderer/ tools/ci/oci_promote.py .github/workflows/{ci,container-image}.yml` → **`BUILD_INPUTS_IDENTICAL=OK`**.
- **Qualification live QA `unleash-airgap` (`verify_k8s_unleash_airgap.py --env qa --compare-dev`)** :
  - 1er passage bloqué au Check 08 (`ErrImagePull` sur le pod sonde éphémère) car `docker.io/dolicorp/aifm-ai-runtime` est privé alors que `qa/unleash-airgap` n'a volontairement aucun `imagePullSecret`. Corrigé par défaut pour QA dans `tools/e2e/verify_k8s_unleash_airgap.py` vers `docker.io/library/python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016`. (1er passage Check 06 à froid : `chat=960 ms`, `in=28`, `out=11`.)
  - 2e passage complet (49 s) : **`ALL K8S UNLEASH AIRGAP CHECKS PASSED (env=qa)`** :
    - Pod `unleash-678f856f8c-8t59l` `2/2 Running` (`0` restart, `qa-worker-03`), `imageID = sha256:fc27f0ff…`, `0` `imagePullSecrets`, `mTLS=0400`, `CA=private-only`, `Certificate/unleash-web-tls Ready`, `PVC/unleash-data Bound truenas-nfs-qa`.
    - OIDC PKCE `S256` (`https://unleash-airgap.qa.k8s.home.arpa`), RBAC `403`, isolation cookie cross-stack (`authenticated=false` / `401` sur `unleash.qa.k8s.home.arpa`), `4/4` CSRF/Origin `403`, SSE `76 ms`, NFS `gen-001797505885363-1-000009`.
    - **Nemotron mTLS** : `validate=OK`, `inventory=1446 ms`, `gen_probe=1107 ms`, conversation streaming `7b4439c1` `turn_latency_ms=933 ms` (`in=5` via cache KV `llama-server` / `in=28` à froid, `out=11`, JSON strict `{"status":"ok","stack":"airgap"}`).
    - **Workflow multi-étapes** : `airgap_wf_d1f9128b` (`run=3cc7f790`, `state=succeeded`, `steps=3`).
    - **Isolation egress & mTLS `TLSv1.3` + `tool_calls`** : `6/6` bloqués (`api.openai.com:443`, `huggingface.co:443`, `openrouter.ai:443`, `engine-v1.ovpt-aifm:8447`, `unleash-web.unleash:7432`, `local_llm_no_client_cert -> HTTP_400`), `engine-v1.ovpt-aifm-airgap:8447 OPEN`, `TLSv1.3`, `tool_calls` `get_time({"city":"Paris"})` (`in=65`, `cached=1`, `out=15`).
    - **Logout & logs** : `Clear-Site-Data`, ancien cookie rejeté (`401`), NDJSON `unleashd=71`, `unleash-web=145`, `invalid=0`, `leaks=0`.
    - **Non-régression Stack 1 Cloud QA** : `unleash-ff7b6d87b-kzflb`, `F_m86 = sha256:afc1f708…`, `restarts=0`, HTTPS 200.
    - **`--compare-dev`** : **`DEV == QA`** exact digest `sha256:fc27f0ffbf9d61782db14efa0ac65fbb2710c71a7f9d288dddca6da5a78c96ef` ; AC DEV et QA distinctes.
  - **`verify-k8s-ha.py --audit-only --env qa`** (lecture seule) : **`PASS=24, EXEMPT(HA-Warm-Recovery)=5, GAP=0, TOTAL=29`**.
  - **Partenaires airgap (parité exacte DEV == QA)** : `ovtp-local-llm` (`llama-chat`/`llama-embed` `sha256:e3f7294e…`, `runtime-tls` `sha256:a8cb0f33…`), `ovpt-aifm-airgap` (`c12-orchestrator` `sha256:9f1d078e…`, `c14-gateway` `sha256:dcf4e4be…`, `engine-v1` `sha256:17fd189a…` — note hors périmètre : `AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST=sha256:f0663157…` sur `engine-v1` et `c12-orchestrator` en DEV & QA), `ai-guard-airgap` (`sha256:8e727660…`).
- **Runs `dev@24fed762` & clôture** : course connue `/home/ci-unleash/setup-pnpm` (`ENOTEMPTY` / `exit 127`) entre `ci` `50038952246` (annulé, supplanté par ce commit de clôture `C3`) et `container-image` `50038952403` (`Dossier`/`cargo-deny`/`GUI` verts ; `Rust (ubuntu-latest)` relancé via `--failed` dès fin de `macos-latest`, sans chevauchement avec `C3`). Promotion `--ff-only` `dev → main` déclenchée une fois `ci` (`C3`) `5/5` et `container-image` `50038952403` `6/6` verts ; **`0` tag `v*`**.
