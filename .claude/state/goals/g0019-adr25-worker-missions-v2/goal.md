# g0019-adr25-worker-missions-v2 — Socle universel opt-in `ADR-25` (`worker-missions.v2`, `GuardPort v1.1` & `Hector Local Pro`)

- Statut : done
- Demandé par Louis le 6 décembre 2026 (mandat d’évolution `ADR-25` sur base `dev@0c11887f`).
- Intégré dans la passe unifiée `4f7c4039992c37495230778643a777b0eb7f0322` (remise : `qualification/aifm/v2-handoff.md`).

## Livrables vérifiés

- **Lot 1** : 5 `MissionKind` (`workflow_run`, `automation_replay`, `code_diagnostic_j05`, `web_research`, `commit_review`) avec continuité `v1`, routes `/llm-relay`, `/artifacts` (>32 KiB + réconciliation), `/events`, backend autonome `aifm_c14_relay` dans `unleash-model-router`, 10 schémas JSON fermés `.claude/schemas/aifm-*.schema.json`.
- **Lot 2** : `GuardPort v1.1 (approval_v1)` dans `unleash-guard-adapter` (aligné `ai-guard@ef876420`, `none_accepted` conservé par défaut, HMAC `v1_1`, `evaluation_id` inter-Pods, `409` / `SUBJECT_REVOKED`), checkpoint `waiting_human_approval` Pod 1 et `unleash worker resume` Pod 2 (exécution unique via Tool Proxy `C15` / `OutcomeUnknown`).
- **Lot 3** : `unleash worker pair --hector-intent <ref>` (`pair.rs`, pull sortant uniquement, `0600`, rejet `.claude/`) et `local_pro.rs` (`Ollama`/`llama.cpp`/`LM Studio` loopback strict, `allow_external=false`, zéro repli cloud).
- **Standalone & Gates** : `check_standalone_dependencies.py` OK (`unleash-aifm-bootstrap` absent de `unleashd`/`client`/`tui`/`gui`), `validate.py` `0 errors`, `16/16` nouveaux tests d’intégration `ADR-25` verts sur Linux et macOS. Prérequis partenaires `AIFM-031` documentés en toute transparence dans `qualification/aifm/v2-handoff.md`.
