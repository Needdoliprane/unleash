# g0016-gui-ux-redesign-v2 — Refonte GUI et parcours locaux

- Statut : done
- Demandé par Louis le 5 décembre 2026.
- Branche locale `audit/astra-6.2-gui-ux-redesign-v2`, worktree `.claude/worktrees/audit-astra-6-2-gui-redesign-v2`.
- Base `443ed69704fe96c81200273affbc9d43fca1f4d6`, Round 1 `75bb1e0e4dce29741892868c04d7c4698b05cfeb`. Intégration et publication réservées à Antigravity.
- Mandat et critères détaillés dans [la demande de Louis](/Users/louis/audits/MANDAT-CODEX-ASTRA-6-2-GUI-UX-REFONTE-V2.md). Remise dans [le dossier V2](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05).

## Objectif reformulé

Obtenir une réponse de modèle dans un fil durable et consultable depuis chaque client. Créer et piloter workflows et agents sur leurs graphes. Rendre chaque espace compréhensible et actionnable, y compris au clavier et à 320 pixels avec le texte doublé. Les actions, permissions et faits observés proviennent du daemon.

## Critères de terminé

- F-01 à F-05 et défauts découverts corrigés avec régression unitaire et parcours réel.
- Chat sur socket réel, pair de modèle local, profil versionné, provenance, admission 5/50, arrêt, refus des politiques, persistance après rechargement.
- Graphe engagé unique et connexité des topologies, édition visuelle, publication, cycle du run, CSV réparé et exécuté. Couplage agents et événements sur les trois niveaux.
- Treize routes utilisables, sélection du projet et de l’espace, reconstruction/recherche, vérification de modèle, PTY et instantanés comparés.
- Matrice Chromium 320/390/768/1440, deux thèmes, texte normal et doublé, mesures AA, clavier et revue des images.
- Gates renderer, Rust, fixtures, ts-rs, dossier, SBOM et outillage sur le commit final, justificatifs et intégrité des chemins, qualification sur les caches communs confirmés par Louis et retrait vérifié des copies de démarrage et du target privé après leur dernier usage.

## Remise locale à Antigravity

La clôture de cette fiche prend effet lorsque le reçu d’intégrité et les contrôles de la synthèse identifient le même commit. La revue porte sur la tête locale de `audit/astra-6.2-gui-ux-redesign-v2`. La [synthèse de qualification](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/00-SYNTHESE-REFONTE-V2.md) donne le SHA remis et les résultats effectivement lus. Le [reçu d’intégrité](/Users/louis/audits/unleash-gui-redesign-v2-astra-6-2-2026-12-05/artifacts/integrity.json) atteste les conditions de sortie pour ce SHA. Antigravity conduit la double revue et décide de l’intégration sur `dev`.

## Périmètre de la revue

La définition qualifiée a suivi le cycle préparation, démarrage, pause, reprise et annulation. Le journal conserve aussi le résultat du run à garde finale fausse, la réaffectation avec conservation de la politique du rôle et les preuves de lecture du fil de 43 messages. Les quatre rapports et le reçu d’intégrité identifient le commit contrôlé, la réponse exacte du modèle local, les preuves propres à chaque parcours et les limites observées. Les décisions de revue et d’intégration relèvent d’Antigravity.

## Suite de qualification

Sur le candidat `71312b9c`, le PTY a refusé une entrée avec un bail expiré. La demande explicite de reprise par son propre titulaire a également échoué. Le contrat F011 autorise une nouvelle acquisition dans ce cas. Le constat V2-71 a été achevé par Antigravity après interruption de quota Codex : réacquisition du même PTY et projection TUI autoritaire (`b440b0f3`, `4d09a3a5`), intégration de `dev@9736562f` (`cc995c6c`), puis stabilisation des tests parallèles (`3dcb1b7d` : `ManualClock` dans `conversation_service_tests.rs` et reprise bornée sur `IncompleteDescriptorList` dans `crates/unleash-platform/src/tcp_listener/linux.rs`).

## Clôture et intégration (Antigravity)

- **Double relecture indépendante** : **2/2 `APPROUVER`** (zéro constat bloquant : relecture Rust/V2-71/TUI/CLI/contrats jusqu’à `3dcb1b7d` et relecture GUI Renderer/Chat/Graphes/F-01..F-05/Parité/Sécurité).
- **Contrôles finaux sur `3dcb1b7d`** :
  - Rust Docker Linux (`/cargo-target/shared`) : `cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `2 176` tests workspace (`0` échec, `98` ignorés), `TS_RS_DRIFT=0`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`, `54` fixtures `--ignored` (`0` échec).
  - GUI Renderer (SSD APFS) : `format:check`, `typecheck`, `lint`, `60/60` fichiers / `476/476` tests Vitest, build Vite (`424,29 kB` max, zéro avertissement).
  - Dépendances & outillage : `cargo-deny --offline check` OK (`advisories`, `bans`, `licenses`, `sources`), `tools/test_*.py` (`35` OK, `1` skip Linux), `validate.py` (`0 errors`), `generate_sbom.py --check` OK.
- **Intégration** : fast-forward de `dev` depuis `audit/astra-6.2-gui-ux-redesign-v2`, push sur `origin/dev`, retrait des deux worktrees d’audit et contrôle CI 5/5 vert.
