# g0038-consolidated-claude-codex — Clôture Consolidée Audits Claude (04/06) + Codex (52 & 53) (Mandat 58)

- Statut : done
- Demandé : 2026-12-12T14:00:00+01:00 par l'utilisateur ; outil : Antigravity
- Branche : `dev` (fusionné depuis `fix/consolidated-claude-codex`, promu fast-forward vers `main`, zéro tag `v*`) ; base : `dev@e9ca6874` (`main@b760ba0a`)
- Options : merge=oui (dev puis main si 100 % gates + CI + QA verts, aucun tag v*), dry-run=non

## Objectif reformulé

Vérifier au HEAD courant (`dev@e9ca6874`) et clôturer intégralement l'ensemble des constats consolidés des audits Claude (`AUD-UNL-001..022`, `UNL-PNC-1..12`, `FV-3`, `NEW-UNL-CI`, `AUD-GUARD-009`, `AUD-X-010/011/016/017`) et Codex (`CDX-UNL-001..037`, `CDX-SYS-005..008`, `CDX-SYS-010/011/012/016/020`), en quatre lots stricts (TDD RED → GREEN, zéro patch feignant, zéro mock complaisant) :

1. **Lot 1 — GuardPort v1.1, 13 vecteurs JCS/HMAC épinglés + `kid` multi-clés, OIDC Web `viewer` lecture seule & import secrets Web durable** (`CDX-UNL-001/002/003/008/016/031`, `AUD-UNL-001/004/005/006/022`, `CDX-SYS-008/020`, `FV-3`, `PNC-G11`).
2. **Lot 2 — Worker v2 (`succeeded`/6 états, validation checkpoint pré-exécution, reprise publications, profil appairé atomique, C14 & shards ADR-26 depuis `worker run`, `CDX-SYS-005..007`) & Workflows/Harness/Catalogue (`CDX-UNL-013/015/022..025`)**.
3. **Lot 3 — Sécurité locale, cohérence transports modèles (`CDX-UNL-020/021`), `trusted_proxies` (`UNL-PNC-2`), persistance K8s & sondes (`CDX-UNL-006/007/010/017..019`), arbitrage explicite `UNL-PNC-1..12`**.
4. **Lot 4 — CI bloquante `ci-gate` dans `container-image.yml` (`CDX-UNL-009` / `NEW-UNL-CI`), durcissement tests & scripts (`CDX-UNL-026..033`), synchronisation documentaire complète (`CDX-UNL-034..037`), portes complètes, merge `dev`, CI 100 % verte + Docker Scout `0C/0H fixable`, redéploiement & E2E K8s DEV + QA 100 % PASS, puis promotion `main`**.

## Rattachement

Mandat 58 — Sources : `04-AUDIT-UNLEASH.md`, `06-VERIFICATION-CLOTURE-REMEDIATION.md`, `04-REVUE-UNLEASH.md`, `05-REVUE-SYSTEME-COMPLET.md`.

## Critères de terminé

- [x] Lot 1 : GuardPort v1.1 Phase 2 + 13 vecteurs JCS/HMAC épinglés SHA-256 + `kid` multi-clés + test contre vrai `ai-guard` + OIDC Web `viewer` lecture seule (`403` mutations/secrets) + import Web durable lié acteur/échéance.
- [x] Lot 2 : Worker v2 (6 états, checkpoint validé avant travail local, reprise publications, profil appairé atomique, C14 & shards ADR-26 câblés) + expiration `workflow_timers` (`013`), `preview_digest` dans `StartRun` (`015`), tarifs `Catalog` à l'admission (`022`), `for_each` (`023`), simulation (`024`), refus `PublicationOnly` avant engagement (`025`).
- [x] Lot 3 : Transports modèles homogènes (`020`/`021`), `trusted_proxies` restreint (`UNL-PNC-2`), vérification/clôture `006`/`007`/`010`/`017`/`018`/`019` et `UNL-PNC-1..12`.
- [x] Lot 4 : `ci-gate` bloquant dans `container-image.yml` (`009`), corrections `026..033`, documentation `034..037`, portes locales + CI 100 % vertes + Scout `0C/0H`, redéploiement & E2E DEV + QA 100 % PASS, promotion `dev` → `main` et matrice exhaustive 100 % clôturée dans `HANDOFF.md`.

## Plan

| Tâche | Objectif | Écriture exclusive | Dépend de | Rôle | Niveau / modèle | Vérification | Statut |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | Recon exhaustive des 4 rapports d'audit, branche `fix/consolidated-claude-codex`, `HANDOFF.md` | `.claude/state/goals/g0038-*/`, `HANDOFF.md` | — | `coordinator` | `frontier` | Branche `fix/consolidated-claude-codex` sur `e9ca6874` | done |
| T1 | Lot 1 — GuardPort v1.1 + 13 vecteurs + `kid` multi-clés + OIDC `viewer` RO + Web secret import durable | `crates/unleash-{guard-adapter,action-broker,daemon,web,store}/` | T0 | `implementer` | `frontier` | RED → GREEN + vrai `ai-guard` + `oidc_pkce_jwks` + `security_hardening` | done |
| T2 | Lot 2 — Worker v2 (`004/005/011/012/029/030`, `SYS-005..007`) & Workflows/Catalogue (`013/015/022..025`) | `crates/unleash-{aifm-bootstrap,cli,daemon,store,harness,protocol,model-router}/` | T1 | `implementer` | `frontier` | Tests RED → GREEN par fiche | done |
| T3 | Lot 3 — Transports modèles (`020/021`), `trusted_proxies`, vérif `006/007/010/017..019` & `UNL-PNC-1..12` | `crates/unleash-{model-router,daemon,store,protocol}/`, `deploy/k8s/` | T2 | `implementer` | `frontier` | Tests RED → GREEN + matrice `UNL-PNC-1..12` | done |
| T4 | Lot 4 — `ci-gate` (`009`), tests/scripts (`026..033`), docs (`034..037`), CI, DEV & QA E2E, `dev` → `main` | `.github/workflows/`, `tools/`, `examples/`, `docs/`, `README.md`, `apps/gui-renderer/`, `HANDOFF.md` | T3 | `verifier` | `frontier` | Portes complètes + CI 100 % (`48993810913`/`48993810914`) + Scout `0C/0H` + E2E DEV & QA PASS | done |
