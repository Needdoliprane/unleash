# g0015-aiguard-v1-wiring — Raccordement complet GuardPort v1 (AI-Guard `ef876420`), invalidation inter-brokers & fiabilisation WAL Q15

- Statut : done
- Demandé : 2026-12-05 par l'utilisateur ; outil : Antigravity
- Branche : `task/g0015-aiguard-v1-wiring` ; base : `dev@c5ab8d1229af34a06f08711b7148e22b6d423903`
- Options : merge=oui (intégration fast-forward sur `dev` après double revue indépendante `2/2 APPROUVER`), dry-run=non

## Objectif reformulé

Traiter les 4 points du mandat Unleash ↔ AI-Guard (`origin/feat/unleash-guard-v1@ef876420`, en conservant `/Volumes/personal_folder/ai-guard` strictement en lecture seule et Unleash 100 % autonome par défaut en `BrokerOnly`), tout en corrigeant le flake déterministe Ubuntu CI du test WAL Q15 (`t_f002_002_wal_profile_and_build.rs:454`) :

1. **[P1 — Identités révocables complètes]** : propager `invocation_id`, `attempt_id`, `replay_worker_id`, `skill_id`/`skill_version`, `role_id`/`role_version`, `agent_id`, `mission_id`, `principal_id` et `control_plane:<id>` (`cause_ref`) jusqu'à la projection HTTP `GuardPort` (`GuardSubjectSnapshot` + `WireEvaluateRequest::from_broker_request` + `WireRevocationRequest`), sans casser le manifeste `ActionSubject` (`skip_serializing_if = "Option::is_none"` sur `skill_version`).
2. **[P1 — Endpoints GuardPort & invalidation du cache inter-brokers]** : câbler en HTTP mTLS + Bearer + HMAC-SHA256 RFC 8785 (8 vecteurs vérifiés) `/v1/capabilities`, `/v1/revocations`, `/v1/revocations/{id}`, `/v1/policy/summary` et `/v1/audit/{ref}` dans `HttpGuardAdapter`, et implémenter l'invalidation immédiate inter-brokers du cache `Allow` via `revocation_epoch` partagé (`BrokerJournalPort`, `InMemoryBrokerJournal`, `SqliteBrokerJournal`, `unleash-store::policies_secrets`, schéma courant ADR-23 sans migration legacy) avec écriture/lecture *fail-closed* avant mutation locale.
3. **[P1 — Résolution d'approbation Phase 2 distante]** : câbler `ActionBroker::resolve_action_approval` vers `POST /v1/evaluate` Phase 2 (`previous_evaluation_id` + attributs `approval_resolution` signés priorisés avant `resource_ref_*`), en qualifiant séparément le circuit distant et le circuit local (`BrokerOnly`), sans bascule silencieuse vers le local lorsque `guard_capabilities.supports_remote_approval == false`.
4. **[P2 — `x-unleash-timeout-ms` & IPv6 crochetée]** : émettre `x-unleash-timeout-ms` (`100..=60_000` ms) sur les requêtes HTTP `HttpGuardAdapter`, formater les endpoints IPv6 avec port en `[addr]:port` dans `effects.rs`, et gérer l'équivalence IPv6 crochetée / zones non vides dans `authority.rs` (`network_host_allowed`, `is_loopback_host`, `validate_no_permission_expansion`).
5. **[Test opt-in `agentsandbox` & CI/WAL Q15]** : ajouter le test d'intégration croisée opt-in `#[ignore]` `t_lot5_aiguard_bin_` (`t_f017_aiguard_bin.rs`, exclu dans `.github/workflows/ci.yml`, `tools/bench/gates.sh` et vérifié dans `tools/test_sbom.py`), et fiabiliser `t_q15_proactive_passive_and_restart_rescue_prevents_false_wal_stop` (`checkpoint_truncate()` après arrêt du lecteur bref, après vérification des checkpoints proactifs pendant le burst).

## Rattachement

Programme : `g0000-v1` — Jalons impactés : `M1`, `M6`, `M7` (`F002`, `F017`) — Invariants : `INV-001..INV-065` inchangés ; autonomie standalone Unleash (`BrokerOnly` par défaut, zéro dépendance runtime/CI sur un dépôt partenaire) strictement préservée.

## Critères de terminé

- [x] **Item 1 (`6b24b41c`, `d5d436fb`)** : propagation complète des 7 catégories d'identités révocables dans `GuardSubjectSnapshot`, `WireEvaluateRequest`, `WireRevocationRequest`, `ActionBroker` et `unleash-store::policies_secrets` (`t_f017_revocable_identities.rs`, `broker_journal_sqlite_tests.rs`).
- [x] **Item 2 (`fdaed2db`, `9e15414f`, `8bc9b80f`)** : endpoints HTTP mTLS+Bearer+HMAC `/v1/capabilities`, `/v1/revocations`, `/v1/revocations/{id}`, `/v1/policy/summary`, `/v1/audit/{ref}`, 8 vecteurs JCS+HMAC AI-Guard vérifiés octet par octet (`t_f017_guard_adapter.rs`), invalidation inter-brokers `revocation_epoch` (`t_f017_cache_inter_broker.rs`, `broker_journal_sqlite_tests.rs`) et gouvernance partagée *fail-closed* sans split-brain (`t_f017_shared_governance_sync_fails_closed_without_local_mutation`, `t_f017_shared_revocation_prevents_peer_broker_split_brain`).
- [x] **Item 3 (`864a99e9`, `8bc9b80f`)** : résolution Phase 2 distante (`previous_evaluation_id` + 7 attributs `approval_resolution`, `409 Conflict`, rejet humain, fenêtre résiduelle, révocation inter-phases, refus *fail-closed* si `supports_remote_approval == false` ou dérive `guard_revision`) et circuit local `BrokerOnly` qualifiés séparément (`t_f017_remote_approval.rs`).
- [x] **Item 4 (`222bd1bf`, `8bc9b80f`)** : en-tête `x-unleash-timeout-ms` (`100..=60_000` ms) émis dans `HttpGuardAdapter`, formatage IPv6 `[addr]:port` dans `effects.rs`, zones IPv6 non vides et non-expansion dans `authority.rs`.
- [x] **Preuve croisée opt-in `agentsandbox@ef876420` & gates (`2b1adb7e`, `f4c3ef5b`, `8bc9b80f`)** :
  - Exécution réelle de `t_lot5_aiguard_bin_full_mtls_v1_contract_revocations_phase2_and_inter_broker` contre `agentsandbox` compilé depuis `origin/feat/unleash-guard-v1@ef876420` (clone jetable supprimé après contrôle, `/Volumes/personal_folder/ai-guard` intact à `c4c4d2a7`) : `1 passed, 0 failed` en `3.61 s` (avant rebase sur `ea177a3f`).
  - Parité `--skip t_lot5_aiguard_bin_` et `--skip ownership_listener_fixture_child` vérifiée dans `.github/workflows/ci.yml`, `tools/bench/gates.sh` et `tools/test_sbom.py` (`35` tests Python, `0` échec, `generate_sbom.py --check` OK).
  - Test WAL `Q15` fiabilisé (`f4c3ef5b`, vérifié `5/5` consécutifs sous Docker Linux en `~0.33 s`).
  - Banc Docker Linux `unleash-bench-m4b-20261125` sur `8bc9b80f` : `cargo fmt --all -- --check` OK, `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings` OK, `cargo test --workspace --all-features --locked --offline --no-fail-fast` (**`1 977` passés, `0` échec, `89` ignorés**), `ts-rs` drift `0`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline` OK, suite `-- --ignored` fixtures (**`46` passés, `0` échec**).
- [x] **Double revue indépendante (`2/2 APPROUVER`)** : Relecteur #1 (`b7e9c2fc`, périmètre broker/store/daemon/WAL) -> `APPROUVER` sur `c5ab8d12..8bc9b80f` après levée de 2 bloquants (`8bc9b80f`) ; Relecteur #2 (`777bea75`, périmètre guard-adapter/wire/CI/standalone) -> `APPROUVER` sur `c5ab8d12..f4c3ef5b` (périmètre inchangé sur `f4c3ef5b..8bc9b80f`).

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| lot1-4-aiguard-wiring | Implémentation TDD des 4 items Unleash ↔ AI-Guard `ef876420` + preuve croisée `agentsandbox` | `.claude/worktrees/g0015-aiguard-v1-wiring` | `dev@503d7a5c` | implementer | frontier | `1 939` + `46` fixtures Docker + `agentsandbox@ef876420` `1/1` (`3.61 s`) | done (`ea177a3f`) |
| rebase-q15-and-ci | Rebase sur `dev@c5ab8d12`, parité skips CI/gates/`test_sbom.py`, fix déterministe WAL Q15 | `.claude/worktrees/g0015-aiguard-v1-wiring` | `dev@c5ab8d12` | coordinator | frontier | `35` tests `tools/`, SBOM OK, Docker `1 973` + `46` fixtures + `5/5` Q15 WAL | done (`f4c3ef5b`) |
| double-review-and-fixes | Double revue indépendante (`b7e9c2fc` + `777bea75`), levée des 2 bloquants broker + zones IPv6 | `.claude/worktrees/g0015-aiguard-v1-wiring` | `f4c3ef5b` | reviewer + coordinator | pro + frontier | `2/2 APPROUVER`, Docker `1 977` + `46` fixtures + `0` drift `ts-rs` | done (`8bc9b80f`) |

## Actions de clôture ouvertes

Aucune action ouverte dans le périmètre `g0015-aiguard-v1-wiring`. Les `240` preuves `qualification/evidence/EV-*.json` conservent leur bilan honnête (`11 passed, 208 partial, 21 not_run, 0 failed`) et les portes externes (`EXT-*`, `GATE-GUIDED`) restent suivies dans [g0000-v1](../g0000-v1/goal.md).

## Résultat

Clôturé sur `task/g0015-aiguard-v1-wiring` (`8bc9b80f` + clôture état `.claude/`), double-approuvé (`2/2 APPROUVER`) et prêt pour intégration fast-forward sur `dev` et push sur `origin/dev`.
