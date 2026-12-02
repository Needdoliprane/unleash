# Journal g0010-aifm-worker-pull

- 2026-12-02T21:12:42Z | cadrage | Démarrage de la tranche 1 (`task/g0010-aifm-worker-pull/slice1` depuis `dev@2cc63595`) : crate opt-in `unleash-aifm-bootstrap`, CLI `unleash worker bootstrap --aifm-config`, suite E2E `t_g0010_aifm_worker_pull`, contrat HTTP mTLS aligné sur `ovpt-aifm/infra/orchestration/{worker_http.py,missions.py,worker-http.md}`.
- 2026-12-02T21:41:06Z | gouvernance | Consigne de Louis : compléter ADR-24 + index, `rust-workspace.md`, `specs/aifm-worker-pull.md` + `.claude/README.md`, 6 schémas Draft 2020-12 + `.claude/examples/aifm-worker-*.json`, fiche `g0010-aifm-worker-pull/goal.md`, SBOM et contrôle `validate.py` (`0 errors, 0 warnings`).
- 2026-12-02T21:45:00Z | réalisation | Correction des lints Clippy (`too_many_lines` découpé en helpers dans `config.rs`, `.clone()` dans `bootstrap.rs`, backticks `ServiceAccount` dans `wire.rs`) et formatage Rust complet prêt pour le banc Docker `shared`.
