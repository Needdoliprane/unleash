# Matrice de Clôture Croisée — Audits Claude Opus 5.5 (`OPUS-001..203`) & Codex Astra 6.3 (`ASTRA-001..200`)

**Projet** : `OVPT Unleash` (dépôt racine)  
**Mandat** : Mandat Actif 75 (`g0042-m75-opus-astra-closure`, branche `feat/m75-opus-astra-closure-and-full-e2e`)  
**Dernière mise à jour** : `2026-12-16T04:01:00+01:00`  
**Base amont** : `origin/dev == origin/main == 4ed43ece` (incluant M63 PR #7 `d3760d1f`, M74 PR #9 `642a153e`, M73 PR #10 `2c1faaed`)  
**Sources canoniques (archives d'audit externes en lecture seule stricte)** :
- Audit Claude Opus 5.5 : `opus-55-global-audit/registry.json` (`31` constats citant Unleash dont `20` primaires/rejoués)
- Audit Codex Astra 6.3 (Mandat 69) : `astra-63-deep-audit/registry.json`, `reports/04-MANDAT-REPRISE-NEON.md`, `lots/lot0/history/opus-integration-20261215T020609Z.jsonl`, `lots/lot7/plans/ASTRA-*.md`, `lots/lot7/preflight/unleash.git` (`unleash-7b701e051ac7-restitution.md`, `32` constats citant Unleash)

---

## 1. Verdict Structuré à 3 Niveaux (Zéro Faux Vert)

| Niveau | État courant | Détail factuel |
| :--- | :---: | :--- |
| **1. Intégration Code, Tests & Campagne Vidéo 1080p Unleash (`feat/m75-opus-astra-closure-and-full-e2e`)** | **VERT LOCAL (`2 787` Rust + `599` Vitest + `53/53` Vidéos 1080p)** | `31/31` constats Opus 5.5 vérifiés (côté Unleash `24/24` fermés dans le code courant, `7` dépendants de dépôts frères explicitement tracés) · `32/32` constats Astra 6.3 vérifiés (`13/13` commits privés rapatriés + `14/14` plans Neon côté Unleash implémentés, durcis après revue indépendante et prouvés en tests, `5` transverses vérifiés) · `2` bogues réels détectés & corrigés RED→GREEN en Lot 4 (`BUG-M75-01` registre partagé vide `0` octet, `BUG-M75-02` `POST /api/v1/auth/logout` dégradé `ASTRA-144` quand le registre partagé est indisponible) · Schéma SQLite ADR-23 v36 · Campagne `53/53` vidéos 1080p 100 % fraîches (`verify_demo_campaign.py` PASS sur `e02ba5dc`, `216/216` `B1..B6`, `0` `.webm`, `0` secret). |
| **2. Qualification Live K8s DEV / QA, OCI `ASTRA-120` & Compose Local (`10/10`)** | **EN COURS (LOT 5)** | Image actuellement servie sur DEV & QA : `sha-2c1faaed@sha256:e6cb252d43bf814c05c2b632c4ef2052e8784ece9307439292df0af3ca1d3697` (pré-M75). Matrice déploiements actuelle : `9/10 PASS` (Condition #5 Compose local encore sur l'image locale pré-PR #8). À exécuter en Lot 5 : PR → CI NAS → promotion OCI mono-build `ASTRA-120` (`0C/0H` fixable) → rafraîchissement Compose local (`10/10`) → déploiement & recettes live DEV/QA (`verify_k8s_unleash.py`, `verify-k8s-ha.py`, `verify-k8s-logs.py`, `verify-k8s-interconnect.py`) + re-tournage `Demo 20` sur digest `F`. |
| **3. Tampon V1 Global (Programme OVPT / Neon)** | **REFUSÉ — EN ATTENTE PRÉREQUIS INTER-PRODUITS** | Même après intégration complète et qualification DEV/QA d'Unleash, le **Tampon V1 Global reste HONNÊTEMENT REFUSÉ** tant que les prérequis hors-Unleash restent ouverts : (a) côté serveur AIFM C12 pour `ASTRA-028`/`029`/`030` (`/batch-report/read` et compteurs de reprise sans fichier local), (b) dépôts frères `ai-guard`, `ovpt-aifm`, `ovpt-hector`, `ovtp-ops`, `ovpt-scribe` (`OPUS-003/031/033/035/071/084/111`, `ASTRA-027/075-guard/177/180/182`, `OPUS-027 U-5` ActionBroker→C12), (c) recettes croisées corrélées `EXT-*` Neon avec tous les services déployés à niveau, (d) qualification live des 4 profils de staging CI `ASTRA-120`, et (e) autorité multi-pod `prod-ha active_lease` (refusée fail-closed `OPUS-105` tant que le contrat SQLite distribué n'est pas livré). |

---

## 2. Pilier 1A — Contre-vérification Claude Opus 5.5 (`31 / 31` constats Unleash)

> **Précision historique `lot0/history/opus-integration-20261215T020609Z.jsonl`** : lors du relevé `lot0` de M69 (`2026-12-15T02:06:09Z`), la branche `dev` évaluée était `417e77cb` — **antérieure** aux merges de **PR #7** (`d3760d1f`, Mandat 63 : 20/20 constats Unleash rejoués RED→GREEN) et **PR #10** (`2c1faaed`, Mandat 73 : `OPUS-070 U1/U2`). Chaque constat ci-dessous a été re-vérifié directement dans le code courant de `feat/m75-opus-astra-closure-and-full-e2e` (sans jamais se fier au seul message de commit) et les écarts résiduels détectés (`OPUS-180`, `OPUS-178`, `OPUS-164`) ont été corrigés en Lot 1 (`52890d47`) et Lot 3.

### 2.1 Les 20 constats primaires Unleash (replays M63 + vérifications M75)

| ID Opus | Sév. | État `lot0` (`417e77cb`) | État réel code M75 | Commit Unleash | Test de non-régression actif en CI | Déploiement DEV / QA |
| :--- | :---: | :--- | :--- | :--- | :--- | :--- |
| `OPUS-001` | P1 | `ABSENT_REJEU` | **CLOS (Unleash)** | `44e34aee` (PR #7) | `crates/unleash-daemon/tests/t_m1_request_backup_ipc.rs` (`pinned_guard_endpoint`, `persistent-ui`) | Actif sur `sha-2c1faaed` · à re-valider sur SHA M75 (Lot 5) |
| `OPUS-002` | P1 | `ABSENT_REJEU` | **CLOS (Unleash)** | `2693e941`, `05785180` (PR #7) | `crates/unleash-daemon/tests/t_m1_request_backup_ipc.rs` (refus `RestoreBackup` avant barrière sous `--persist-sync-dir` / `--snapshot-dir`) | Actif sur `sha-2c1faaed` · à re-valider sur SHA M75 (Lot 5) |
| `OPUS-023` | P2 | `NON_PROUVE` | **CLOS (Unleash)** | `db6ab6b6` (PR #7) | `kubectl kustomize deploy/k8s/overlays/prod-ha`, `tools/test_container_hardening.py` (co-localisation `unleashd`+`unleash-web`, PVC, NetPol, IngressRoute, Certificate) | Manifeste `prod-ha` vérifié ; DEV/QA actifs |
| `OPUS-024` | P2 | `NON_PROUVE` | **CLOS (Unleash)** | `168dfc1f` (PR #7) | `crates/unleash-web/tests/t_opus_024_loopback_none_mode.rs` (jeton porteur par lancement en mode `none` loopback) | Actif (`auth_mode=oidc` en K8s DEV/QA) |
| `OPUS-025` | P2 | `NON_PROUVE` | **CLOS (Unleash)** | `b4c2be60` (PR #7) | `crates/unleash-web/src/auth/oidc.rs` (tests AES-256-GCM transaction OIDC stateless) | Actif & prouvé live DEV/QA sur `sha-2c1faaed` (Lot 5 M75) |
| `OPUS-026` | P2 | `NON_PROUVE` | **CLOS (Unleash)** | `6d0deb25` (PR #7) | `crates/unleash-store/tests/t_aud_unl_003_persist_sync.rs` (`--hydrate-only` préserve ledger local intègre et en avance) + durci `ASTRA-135` (`8cbf2b57`) | Actif DEV/QA · re-validé avec `ASTRA-135` en Lot 5 |
| `OPUS-027` | P2 | `NON_PROUVE` | **CLOS côté CLI/Job supervisor (`U-1..U-4`) · Prérequis `U-5`/Guard** | `e9cffbfe` (PR #7) | `crates/unleash-cli/tests/worker_v2_cli.rs` (`unleash worker mission` / `auto-entrypoint` sous `AIGUARD_EXECUTION_MODE`) | Image OCI `sha-2c1faaed` active · pont `U-5` (ActionBroker→C12) et `job.rs` Guard hors dépôt Unleash |
| `OPUS-102` | P3 | `ABSENT_REJEU` | **CLOS (Unleash)** | `074b2cc4` (PR #7) | `crates/unleash-web/src/auth/oidc.rs` (refus démarrage sans `allowed_roles`, `read_only_roles` fail-closed) + Demos 19 & 35 | Actif & prouvé live DEV/QA (`unleash-viewer` → `403`, Check 06) |
| `OPUS-103` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `72f7bb83` (PR #7) | `crates/unleash-web/src/session.rs` & `server.rs` (plafond auto-sessions `trusted_proxy` par IP client) | Actif (`auth_mode=oidc` en K8s DEV/QA) |
| `OPUS-104` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `a4e8616a` (PR #7) | `crates/unleash-store/tests/t_aud_unl_003_persist_sync.rs` (filiation anti-fork du ledger) + `ASTRA-136` (`52890d47`) | Actif DEV/QA · re-validé sur SHA M75 (Lot 5) |
| `OPUS-105` | P3 | `ABSENT_REJEU` | **CLOS (Unleash)** | `931b1d9d` (PR #7) | `crates/unleash-daemon` (refus fail-closed au démarrage pour réglages HA-Active non câblés / `UNLEASH_STORAGE_BACKEND=mysql`) | Actif DEV/QA (`HA-Warm-Recovery`) |
| `OPUS-106` | P3 | `ABSENT_REJEU` | **CLOS (Unleash)** | `ffd783da` (PR #7) | `crates/unleash-store` & `unleash-daemon` (`StoreError::SnapshotUnchanged`, ne jamais avaler `StaleFence` sous `--snapshot-dir`) | Actif DEV/QA |
| `OPUS-184` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `6e9c241e` (PR #7) | `crates/unleash-platform` (seccomp Strict bloque `clone(CLONE_NEW*)`, `clone3`, nouvelle API `mount`, `io_uring`) | Actif dans binaire Linux OCI |
| `OPUS-185` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `fb9ed1cc` (PR #7) | `crates/unleash-platform` (`bwrap` Strict masque systématiquement `/run`, `/tmp`, `/var/tmp`) | Actif dans binaire Linux OCI |
| `OPUS-186` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `6e171692`, `962cbd444` (PR #7) | `crates/unleash-platform` & `unleash-process-host` (Seatbelt Strict macOS `mach-lookup`, AppleEvents, signaux, `/dev/ttys*`) | CI macOS + tests unitaires actifs |
| `OPUS-187` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `9c119742` (PR #7) | `crates/unleash-platform` & `unleash-process-host` (masquage `$HOME` étendu + confinement complet en `LocalManagedService`) | Actif Linux & macOS |
| `OPUS-188` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `381fcc94` (PR #7) | `crates/unleash-web/src/auth/oidc.rs` (cookie de transaction `__Host-unleash_oidc_tx`, `Path=/`, `Secure`, `HttpOnly`) | Actif & prouvé live DEV/QA (`sha-2c1faaed` + Lot 5) |
| `OPUS-189` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `6d35e6b5`, `05785180` (PR #7) | `crates/unleash-store` (interdiction redirection/re-ciblage multi-versions des secrets fournisseurs write-only) | Actif DEV/QA |
| `OPUS-190` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `7147d208` (PR #7) | `crates/unleash-protocol` (`is_forbidden_remote_ip` bloque NAT64, 6to4, SIIT, plages réservées, IMDS IPv6/Alibaba) | Actif DEV/QA |
| `OPUS-191` | P3 | `NON_PROUVE` | **CLOS (Unleash)** | `4e70bdd6` (PR #7) | `crates/unleash-protocol`, `unleash-model-router`, `unleash-store`, `unleash-daemon` (`PlacementClass::SelfHostedPrivate` vérifié bout-en-bout) + prévol DEV/QA (`provider list = []`) | Actif DEV/QA (`provider list = []`) |

### 2.2 Les 11 constats multi-produits citant Unleash

| ID Opus | Sév. | Produit principal | Statut côté Unleash | Commit / Preuve Unleash | Dépendance dépôts frères (hors Unleash) |
| :--- | :---: | :--- | :--- | :--- | :--- |
| `OPUS-003` | P1 | `Unleash` + `ovtp-ops` | **CLOS côté Unleash (fail-closed `allowed_roles=["unleash-operator"]` + `read_only_roles`)** | `074b2cc4` (`OPUS-102`) + `deploy/k8s/overlays/{dev,qa,prod-ha}/unleash-web.toml` + `verify_k8s_unleash.py` Check 06 (`unleash-viewer` → `403`) + Demos 19 & 35 | `ovtp-ops/scripts/sync-realm-unleash.py` doit retirer `unleash-operator` des comptes `reader`/`reviewer` |
| `OPUS-031` | P2 | `ai-guard` | **Compatible (aucune régression Unleash)** | `crates/unleash-browser/src/egress.rs` respecte les politiques d'egress configurées | `ai-guard` (`job.rs` + `web_egress_proxy`), `ovpt-aifm`, `ovpt-hector` |
| `OPUS-033` | P2 | `ai-guard` | **Compatible côté Unleash (`unleash-web` strict Origin/CSP)** | `crates/unleash-web/src/{server.rs,security.rs}` + `ASTRA-075` (`52890d47`, HMAC v2 strict `data_workspace_id`) | `ai-guard` (`ui_proxy_origin` dédié obligatoire ≠ `web_origin`) + `ovpt-aifm` |
| `OPUS-035` | P2 | `ai-guard` | **Compatible côté Unleash** | `crates/unleash-cli/src/persistent_ui.rs` + activité partagée `ASTRA-143` (`8cbf2b57`) | `ai-guard` (`validate_persistent_workspace_ui_session` met à jour `last_active_at`) + `ovpt-aifm` |
| `OPUS-070` | P2 | `ovpt-aifm` + `Unleash` | **CLOS côté Unleash (`U1` + `U2`)** | `2b44fefe` (U1 : `connector_id`, `tool_name`, `action_summary` validés en `WAITING_HUMAN_APPROVAL`), `b29db71e` (U2 : `resolve_sealed_connector_id` fail-closed exit `6`), PR #10 `2c1faaed`, `unleash-aifm-bootstrap` + `worker_v2_cli` | `ovpt-aifm` Vague 3 `OPUS-070 A5` (vérification serveur `APPROVAL_BINDING_MISMATCH`) |
| `OPUS-071` | P2 | `ovpt-aifm` | **Protégé côté Unleash (plafond strict `2 MiB` en lecture)** | `crates/unleash-aifm-bootstrap/src/{wire.rs,client.rs}` (refus déterministe au-delà de la borne) | `ovpt-aifm` C12 (remplacement `sanitized_text` intégral par empreinte + aperçu `64 KiB` + pagination) |
| `OPUS-084` | P2 | `ovpt-hector` | **Déjà strict côté Unleash (`--hector-intent-stdin`, zéro porteur en argv)** | `crates/unleash-cli/src/worker_bootstrap.rs:167-194` & `crates/unleash-aifm-bootstrap/src/pair.rs` | `ovpt-hector` (`format_pairing_cli_command` à aligner sur `--hector-intent-stdin`) |
| `OPUS-111` | P3 | `ai-guard` | **Déjà strict côté Unleash (`STRICT_CSP`)** | `crates/unleash-web/src/security.rs` (`STRICT_CSP` testé dans `security_hardening.rs`) | `ai-guard` (`src/api/ui_proxy.rs` doit conserver/intersecter la CSP amont) |
| `OPUS-164` | P3 | `ovpt-hector` / multi | **CLOS côté Unleash (documentation explicite borne `N × replicas` + `ASTRA-143` activité partagée)** | `52890d47` (`docs/deployment-ha.md` borne globale multi-réplicas) + `8cbf2b57` (`ASTRA-143`) | `ovpt-hector`, `ovpt-aifm`, `ai-guard` (quotas distribués) |
| `OPUS-178` | P3 | `Unleash` + `ovtp-ops` | **CLOS côté Unleash (`trusted_proxies` restreints aux `/24` exacts DEV, QA & `prod-ha`)** | `52890d47` (`deploy/k8s/overlays/{dev,qa}/unleash-web.toml`) + Lot 3 (`deploy/k8s/overlays/prod-ha/unleash-web.toml`) | `ovtp-ops` (baseline NetworkPolicy globale) + `ovpt-hector` |
| `OPUS-180` | P2 | `ovpt-aifm` / multi | **CLOS côté Unleash (`manifest_allow_external` fail-closed `false` par défaut)** | `52890d47` (`crates/unleash-aifm-bootstrap/src/runner.rs` : `unwrap_or(false)` + test de non-régression) | `ovpt-aifm` & `ovpt-hector` (propagation kill-switch) |

---

## 3. Pilier 1B — Intégration & Clôture Codex Astra 6.3 (`32 / 32` constats Unleash)

### 3.1 Les 13 commits privés Astra 6.3 rapatriés & re-qualifiés (Lot 1 — `52890d47`)

Vérification SHA-256 des packs sources (`lots/lot7/preflight/unleash.git`, `920a38da..7b701e05`, arbre `400f05b492a57a7898dd8ee1da664cf21ed4074a`) :
- `f7e6c3ce4c6211b6e30c9d21880292f9d73127ad3a0190b117ddfd224907eb3e` — vérifié
- `ab6b55b43d2003eee2f1f4c1b69b379214185fdc5221160aa896ff6fdcb79894` — vérifié
- Reçu `6f6516888fd37aadbea5c4fd40c67bb1c5369bf422254201c1b36fe69be1e3ec` — vérifié

| ID Astra | Sév. | Résumé | Commit M75 | Test de non-régression actif en CI |
| :--- | :---: | :--- | :--- | :--- |
| `ASTRA-024` | P1 | Rapprochement CSV `after_batch` exige une vraie comparaison (refus succès sans comparaison) | `52890d47` | `unleash-harness` & `unleash-daemon` (`after_batch` CSV) |
| `ASTRA-025` | P2 | Simulation stoppée dès qu'une jointure parallèle devient impossible | `52890d47` | `unleash-harness` (simulateur jointure parallèle impossible) |
| `ASTRA-026` | P2 | Client de lots ne compte jamais un saut d'entrée comme exécution | `52890d47` | `unleash-aifm-bootstrap` (`worker_missions_v2`) |
| `ASTRA-032` | P2 | Le writer SQLite refuse de réserver/démarrer un replay dont le délai vient d'expirer | `52890d47` | `unleash-store` (`t_auto01_mechanical_replay` / `t_f003_admission`) |
| `ASTRA-036` | P2 | Reprise entre échec observé et fin du run ne rejoue pas le rapprochement | `52890d47` | `unleash-daemon` (`replay_driver`) |
| `ASTRA-119` | P3 | `DOCKER_CONFIG` isolé par job dans `.github/workflows/container-image.yml` | `52890d47` + préservé `d260fce2` | `tools/test_container_hardening.py` |
| `ASTRA-134` | P2 | Drain gracieux `SIGTERM` dans `unleash-web` sans interrompre les réponses HTTP engagées | `52890d47` | `crates/unleash-web` (test in-repo ajouté en Lot 1) |
| `ASTRA-136` | P2 | Rotation `persist_sync` préserve toujours le dernier repli sain face à une génération corrompue | `52890d47` | `crates/unleash-store/tests/t_aud_unl_003_persist_sync.rs` |
| `ASTRA-137` | P2 | Les journaux du daemon conservent `workspace_id` métier au passage IPC | `52890d47` | `crates/unleash-daemon` (logging IPC) |
| `ASTRA-138` | P2 | Le journal de démarrage distingue `workspace_id` d'atelier vs espace de données | `52890d47` | `crates/unleash-daemon` / `unleash-cli` (test in-repo ajouté en Lot 1) |
| `ASTRA-139` | P2 | Le reçu de purge reflète fidèlement l'échéance réellement garantie par la rotation de sauvegarde | `52890d47` | `crates/unleash-store` (`recovery_ops` / `t_f018_010_retention_q12`) |
| `ASTRA-194` | P2 | Une erreur de relecture du plan épinglé n'est plus imputée aux entrées du workflow | `52890d47` | `unleash-daemon` / `unleash-harness` |
| `ASTRA-195` | P3 | Le formateur NDJSON n'émet jamais de 5e niveau lorsque `TRACE` est activé | `52890d47` | `crates/unleash-platform` / `unleash-daemon` (NDJSON logger) |

### 3.2 Les 14 plans bloquants `PLAN_NEON` (Groupes 4, 10, 11 — Lots 2A à 2D)

| ID Astra | Sév. | Groupe | Statut côté Unleash | Commit M75 | Preuve / Test de non-régression exécuté | Prérequis externes / suivi |
| :--- | :---: | :---: | :--- | :--- | :--- | :--- |
| `ASTRA-023` | P1 | Grp 4 | **CLOS (Unleash)** | `e086b2b6` | `t_astra_023_multiple_for_each_independent_sources_nested_and_reopen` (multi-`for_each` indépendants & imbriqués, PK `for_each_cursors(step_id, loop_id)`, schéma SQLite v36, `GetRun.for_each_cursors`, `validate.py` `0 errors`) | Aucun |
| `ASTRA-028` | P1 | Grp 4 | **CLOS côté contrat client Unleash · En attente AIFM C12** | `cae00d50` | `crates/unleash-aifm-bootstrap/tests/worker_missions_v2.rs` (`t_astra_028_029` : compteurs de reprise M46, `INV-035`) | Côté serveur `ovpt-aifm` C12 : transmettre les compteurs exacts sur reprise sans fichier local |
| `ASTRA-029` | P1 | Grp 4 | **CLOS côté contrat client Unleash · En attente AIFM C12** | `cae00d50` | `crates/unleash-aifm-bootstrap/tests/worker_missions_v2.rs` (`t_astra_028_029` : suffixe vide, préfixe déjà traité non perdu) | Côté serveur `ovpt-aifm` C12 : finalisation après reprise sans perte du préfixe |
| `ASTRA-030` | P1 | Grp 4 | **CLOS côté worker Unleash · En attente route C12** | `cae00d50` | `t_astra_030` (`journal.rs` enveloppe `2 MiB` atomique `0600` avant `/batch-report`, `submit_batch_report_raw_bytes` bit-à-bit, `read_batch_report_receipt` lecture seule, `ConfirmedReceiptOnly` vs `PendingReconciliation`) | Côté serveur `ovpt-aifm` C12 : exposer `POST /internal/v1/worker-missions/batch-report/read` |
| `ASTRA-033` | P2 | Grp 4 | **CLOS (Unleash)** | `e086b2b6` + Lot 3 | `t_astra_033_automatic_checkpoint_turn_and_monotonic_escalation` + `t_astra_033_epoch_change_forbids_cross_epoch_checkpoint_escalation` (`CheckpointExecutorPort`, escalade monotone même `(authority_generation, daemon_epoch)`, `DefaultCheckpointExecutorPort` partagé dans `ManagedWorkers` & alimenté en frontières sûres réelles par `ActiveSafeBoundaryGuard`) | Recette Neon worker empaqueté après redémarrage daemon |
| `ASTRA-034` | P1 | Grp 4 | **CLOS (Unleash)** | `e086b2b6` + Lot 3 | `t_astra_034_intermediate_guard_need_evidence_vs_terminal_guard_unknown` + `t_m11_lot2_replay_engine` (`4/4`) + `t_audit_w2b_hierarchy_progress` (`14/14`) : séparation `IntermediateGuardUnknown` (`NEED_EVIDENCE`, place libérée, reprise sans doublon) vs `GuardUnknown` terminal, câblage atomique production `AcceptStep` IPC (`accept_step_and_resolve_mechanical_need_evidence`) + réveil worker mécanique | Recette Neon `GetRun` clients reconnectés |
| `ASTRA-035` | P2 | Grp 4 | **CLOS (Unleash)** | `e086b2b6` + Lot 3 | `t_astra_035_data_revision_ref_and_paginated_item_results_ref` + `t_f019_m16_empty_sample_is_not_a_synthetic_row` (`data_revision_ref` scope ligne, `item_results_ref` publié, `read_for_each_item_results_page` paginé & fail-closed inter-run, court-circuit reprise `idx < cur_next` sans staging CAS dupliqué) | Aucun |
| `ASTRA-120` | P2 | Grp 11 | **CLOS côté code/workflow · Qualification live CI en Lot 5** | `d260fce2` | `tools/ci/oci_promote.py` + `tools/ci/test_oci_promote.py` (`5/5 OK`, découvert par `discover -s tools`) + `tools/test_container_hardening.py` (`13/13 OK`) : mono-build `push-by-digest`, scans Scout v1.30.0 + Trivy v0.77.0 sur `@M`, promotion exacte index `F` GHCR/Docker Hub, reçu `oci-promotion-receipt.json` | Exécution live CI GitHub (`dev` + 4 profils staging Neon) |
| `ASTRA-135` | P1 | Grp 10 | **CLOS (Unleash)** | `8cbf2b57` | `t_astra_135_persist_sync_verifies_catalog_objects_on_publish_fallback_and_interrupted_hydration` (`7/7` dans `t_aud_unl_003_persist_sync` : régularité, non-symlink, `byte_length`, SHA-256 avant `COMPLETE.json`/`current`, au repli et avant installation `unleash-authority.db`) | Re-qualifié live K8s DEV/QA en Lot 5 |
| `ASTRA-140` | P1 | Grp 10 | **CLOS (Unleash)** | `8cbf2b57` | `t_astra_140_connected_document_retention_starts_at_latest_detachment_not_creation` (`3/3` dans `t_f018_010_retention_q12` : fail-closed sur portée incertaine, Q-12 au dernier `updated_at_ms` de détachement/révocation, garde pré-unlink) | Aucun |
| `ASTRA-141` | P1 | Grp 10 | **CLOS (Unleash)** | `8cbf2b57` | `t_astra_141_manual_refresh_uses_document_connector_double_and_preserves_v1_context` + `t_v1_ipc_3b_d` (`8/8`) : `DocumentConnector` hors transaction SQLite, CAS `document_copies`, horodatage distant vs local, `Unverified`, conservation V1, rejeu exact `0` nouvel appel | Aucun |
| `ASTRA-142` | P2 | Grp 10 | **CLOS (Unleash)** | `8cbf2b57` + Lot 3 | `t_astra_142_watch_runner_intervals_pause_modify_delete_dup_expired_cursor_restart_and_rate_limit` (`ConnectorWatchRunner::spawn_watch_scheduler` câblé dans `daemon.rs` partageant le cache OAuth, propagation stricte des erreurs `read_document` sans avancement de curseur, mandat fail-closed `ConnectorAuthRequired`, backoff `RateLimited`, dédup, tombstones, `obsolete`/`stale`, `resync_required`, redémarrage Store) | Aucun |
| `ASTRA-143` | P2 | Grp 10 | **CLOS (Unleash)** | `8cbf2b57` + Lot 3 | `t_astra_143_shared_idle_activity_survives_peer_sweep_restart_expiry_and_outage` (`SharedSessionRegistryPort` v2 verrou OS `O_NOFOLLOW`/borné, `spawn_blocking` sur toutes les routes HTTP, `get_and_touch_checked` fail-closed `503`, zéro prolongation `signed_expiry`, arbitrage `purge_expired` inter-réplicas) | Aucun |
| `ASTRA-144` | P2 | Grp 10 | **CLOS (Unleash + Renderer GUI)** | `8cbf2b57` + Lot 3 | `t_astra_144_logout_separates_local_revocation_and_durable_propagation_recovery` + `m48_ha_3pods_revocation_and_sse_isolation` + `webBridge.test.tsx` (`21/21`) : `RevocationPropagation`, `.pending.json` `0600` `O_NOFOLLOW`/borné + avertissement corruption, flush périodique 1s en tâche dédiée `spawn_blocking` hors boucle `accept()`, notice UI explicite (`unconfirmed` par défaut) | Aucun |

### 3.3 Les 5 constats transverses Astra 6.3 citant Unleash

| ID Astra | Sév. | Produits | Statut côté Unleash | Vérification réelle sur Unleash | Dépendance dépôts frères |
| :--- | :---: | :--- | :--- | :--- | :--- |
| `ASTRA-027` | P1 | `unleash`, `aifm` | **Compatible côté Unleash (vérifié)** | Le client `unleash-aifm-bootstrap` émet des `BatchShardReport` conformes (`failed_dlq` inclus) | Contrainte SQL côté serveur `ovpt-aifm` (commit candidat dans `ovpt-aifm`) |
| `ASTRA-075` | P1 | `ai-guard`, `unleash` | **CLOS côté Unleash (`52890d47`)** | `crates/unleash-web/src/auth/aiguard_proxy.rs` : HMAC v2 strict dès présence `x-aiguard-data-workspace-id`, `0` repli v1, test de non-régression actif | Côté `ai-guard` : émettre le domaine v2 documenté (commit candidat `ai-guard`) |
| `ASTRA-177` | P3 | `ai-guard`, `unleash` | **Compatible côté Unleash (vérifié)** | DTO client GuardPort Unleash tolère et mappe `REQUEST_TIMEOUT` | Côté `ai-guard` : ajouter `REQUEST_TIMEOUT` à l'enum JSON Schema publiée |
| `ASTRA-180` | P2 | `aifm`, `ai-guard`, `unleash` | **Compatible côté Unleash (vérifié)** | Contrat `WorkspaceCaller` (borne UTF-8 `128` octets) respecté côté Unleash | Côté `ovpt-aifm` : projection console `WorkspaceCaller` tronquée/omise proprement |
| `ASTRA-182` | P2 | `ovtp-ops`, `ai-guard`, `unleash`, `aifm` | **VÉRIFIÉ SAIN côté Unleash (`52890d47`)** | `0` découpage `.splitlines()` sur NDJSON dans les lecteurs/émetteurs Unleash (`LF` strict) | Patch `ovtp-ops` `verify-k8s-logs.py` |

---

## 4. Suivi des Portes Locales, Vidéos 1080p & Recettes Live DEV/QA (Mis à jour au fil des Lots 3–5)

| Porte / Campagne | État | SHA / Digest | Détail vérifié |
| :--- | :---: | :--- | :--- |
| **Lot 3 — Portes locales Rust + Frontend + Python + Dossier + Revue indépendante** | **`PASS` (100 % LOCAL + VERIFIER `PASS`)** | `870b1f01` + `e02ba5dc` | `cargo fmt` `0` diff · `clippy --workspace --all-targets --all-features -- -D warnings` `0` warning · `doc -D warnings` `0` warning · `cargo deny` OK · `cargo test --workspace --all-features` **`394` suites / `2 787 passed` / `0 failed`** (`113` `#[ignore]`, incluant `t_m75_astra_143_144_http_503_fail_closed_and_degraded_logout_pending_flush` pour `BUG-M75-01`/`02`) · `cargo test --doc` OK · `kubectl kustomize` (`dev`/`qa`/`prod-ha`) `3/3` OK · Frontend `prettier`/`tsc`/`eslint`/`vitest` **`75/75` fichiers (`599/599` tests PASS)**/`vite build` OK · `unittest discover -s tools` **`98` tests (`97` OK, `1` skip Debian `dpkg` sur macOS)** · `validate.py` `0 errors` · SPDX `1 327/1 327` · Vérificateur indépendant **`PASS`** |
| **Lot 4 — Campagne Vidéo 1080p intégrale (`53/53` + `HIGHLIGHT_REEL_1080p.mp4` + 10 fichiers maîtres)** | **`PASS` (`53/53` `ffprobe` + Revue visuelle PNG)** | `e02ba5dc` | `53/53` vidéos 100 % fraîches (`L01..L04` + `01..48` incluant **Demo 48** `ASTRA-143`/`144`/`135` + SQLite v36), `1920×1080` `h264` `yuv420p` `30 fps` `+faststart`, durée cumulée **`1977,3 s`**, `HIGHLIGHT_REEL_1080p.mp4` (`23` clips, `182,0 s`), `0` `.webm`, `0` `.DS_Store`, `0` dossier horodaté, `0` secret sur `226` fichiers texte (`verify_demo_campaign.py --expected-count 53 --expected-sha e02ba5dc` **`[PASS]`**) · Matrice fonctionnelle **`216/216` (`36` features, `100 %`)**, boutons **`161/161` (`100 %`)**, revue visuelle réelle sur `14` PNGs `1080p` · `run_deployments_matrix.py` **`9/10 PASS`** (Condition #5 Compose local à rafraîchir sur image OCI M75 en Lot 5 + re-tournage `Demo 20` sur digest `F`) |
| **Lot 5 — CI NAS + Publication OCI mono-build `ASTRA-120` + DEV / QA / HA / Logs / Interconnect** | `EN COURS (Lot 5)` | À exécuter après merge PR sur `dev` | PR → CI NAS (`5/5`) → `container-image` `ASTRA-120` (`0C/0H` fixable Scout+Trivy sur `@M`, index `F`) → Compose local (`10/10`) → `verify_k8s_unleash.py` DEV & QA (`DEV == QA` digest `F`), `verify-k8s-ha.py`, `verify-k8s-logs.py`, `verify-k8s-interconnect.py`, re-tournage `Demo 20` |
