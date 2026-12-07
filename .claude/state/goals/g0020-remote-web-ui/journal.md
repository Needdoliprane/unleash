# Journal g0020-remote-web-ui

- 2026-12-07T00:25:00Z | prérequis | Intégration préalable sur `dev@59e02a36` (`0dd51b35` ADR-26/ADR-27 + merge réconcilié `g0018`/`g0019`/V1.0.0) poussée sur `origin/dev` (CI run `47722202040`).
- 2026-12-07T00:41:20Z | cadrage | Branche `goal/g0020-remote-web-ui` et worktrees `.claude/worktrees/g0020-{remote-web-ui,lot1-gui-core,lot4-web-ui,lot5-deploy}` créés depuis `dev@59e02a36`. Contrat HTTP/SSE `/api/v1/*` verrouillé entre `unleash-web` et `webBridge.ts`.
- 2026-12-07T00:43:09Z | délégation | t01 (Lot 1 `unleash-gui-core` + `unleash-gui` + `unleash-client`) → systems-implementer, strong/inherit (`5a3f5fc5`), worktree `.claude/worktrees/g0020-lot1-gui-core`
- 2026-12-07T00:43:09Z | délégation | t02 (Lot 4 `webBridge.ts` + `RemoteAuthGate` + SSE + Vitest) → ui-implementer, standard/inherit (`38c12b96`), worktree `.claude/worktrees/g0020-lot4-web-ui`
- 2026-12-07T00:43:09Z | délégation | t03 (Lot 5 `deploy/web/` Nginx/HAProxy/AI-Guard ingress aligné `ai-guard@ef82b3cd`) → implementer, standard/inherit (`5073b4a3`), worktree `.claude/worktrees/g0020-lot5-deploy`
