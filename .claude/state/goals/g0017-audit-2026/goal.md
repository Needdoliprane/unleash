# g0017-audit-2026 — Tests live cloud, audit complet pré-V1 et modernisation UI/UX 2026

- Statut : in_progress
- Demandé par Louis le 6 décembre 2026.
- Branche locale `goal/g0017-audit-2026`, worktree `.claude/worktrees/g0017-audit-2026` (base `dev@c33220e6`).
- Lots parallèles intégrés :
  - Lot 1 (`4b6f42c3`) : plomberie cloud live (`claude-haiku-5-5`, `gpt-6-luna`) et 4 correctifs P0 wire/broker.
  - Lot 2 (`2e2287c2`, branche `task/g0017-rust-hardening`) : durcissement Rust P0–P3 (admission/SQLite/concurrence, parsers streaming, sécurité SSRF/DNS/TLS/IPC, TUI, premier lancement, CI, spec, README).
  - Lot 3 (`2dc91d66`, `0fcbe1c6`, `166b2cb0`, branche `task/g0017-ui-2026`) : refonte UI/UX 2026 (design system Light/Dark WCAG 2.2 AA, code splitting `-27,8 %`, `SpaceErrorBoundary`, styles CSP-safe, WKWebView/thème persistant, icônes SVG, squelettes, onboarding 3 étapes).

## Objectif reformulé

1. Brancher et exécuter une campagne réelle de tests live cloud (`#[ignore]`, `UNLEASH_LIVE_TESTS=1`, uniquement `claude-haiku-5-5` et `gpt-6-luna`, sans jamais exposer ni committer `.env`) couvrant les transports Anthropic Messages, OpenAI Responses, OpenAI Chat Completions et le parcours complet daemon + SQLite + IPC + redémarrage.
2. Conduire un audit complet pré-V1 sur 4 axes indépendants : sécurité offensive/défensive, bughunt/concurrence/résilience/perf, UI/UX 2026 & architecture frontend, et angles morts/premier lancement/spec↔code↔doc.
3. Corriger l'ensemble des constats P0/P1/P2/P3 actionnables, vérifier visuellement l'UI 2026 en navigateur headless (clair/sombre, 1440px/390px), passer toutes les gates (Docker Linux Rust, fixtures `--ignored`, `ts-rs`, `cargo-deny`, renderer GUI, dossier `.claude/`, SBOM, 5 tests live cloud) et obtenir une double relecture indépendante `2/2 APPROUVER` avant intégration sur `dev`.

## Critères de terminé

- 5/5 tests live cloud verts (`live_cloud_plumbing` 3/3 + `live_cloud_chat_e2e` 2/2) sur le commit final fusionné avec zéro fuite de secret dans SQLite/IPC/logs.
- Constats P0/P1/P2/P3 des 4 audits corrigés et couverts par des tests de non-régression.
- UI/UX 2026 vérifiée (design system mis à jour, 484+ tests Vitest, bundle initial réduit, inspection visuelle Light/Dark 1440px & 390px avec 0 erreur JS et 0 débordement).
- Toutes les gates locales et Docker Linux vertes (`fmt`, `clippy -D warnings`, `test --workspace --all-features`, `ts-rs` drift 0, `rustdoc -D warnings`, fixtures `--ignored`, `cargo-deny`, `validate.py` 0 erreurs, `current_state.py --check`, `generate_sbom.py --check`, `unittest discover -s tools`).
- Double relecture indépendante `2/2 APPROUVER`, intégration fast-forward sur `dev`, push `origin/dev`, retrait de tous les worktrees `g0017` et contrôle CI GitHub Actions 5/5 vert.

## Points hors périmètre suivis pour le tag V1

- Rafraîchissement des preuves de qualification `qualification/evidence/EV-*.json` (calées sur l'ancrage précédent) lors de la campagne de qualification pré-tag V1.
- Passage de version `0.1.0` → `1.0.0` et icônes/signature du paquet distribuable lors de la release V1.
