# Journal g0002-m1

- 2026-11-17T21:08:42Z | cadrage | Ouverture du sous-goal M1 (`g0002-m1`).
- 2026-11-17T21:11:29Z | délégation | t01a → Systems Implementer, modèle `pro`, worktree `.claude/worktrees/g0002-m1-t01a` (branche `task/g0002-m1/t01a`)
- 2026-11-17T21:11:32Z | délégation | t01b → Systems Implementer, modèle `pro`, worktree `.claude/worktrees/g0002-m1-t01b` (branche `task/g0002-m1/t01b`)
- 2026-11-17T22:00:18Z | compte rendu | t01b commit `270738e` ; reqs=REQ-REC-002,REQ-REC-004,REQ-REC-005,REQ-REC-007,REQ-REC-009,REQ-REC-010 ; Implémentation complète M1 de `crates/unleash-store` (`REQ-REC-002..010`) sur `task/g0002-m1/t01b` (commit `270738e94521357d5abfdf31c63136ba3ed9a9f4`), en respectant le TDD tests-d'abord et les limites strictes du dépôt :

- **Schéma SQLite V003 & Migrations (`migrations.rs`, `config.rs`)** : montée vers `CURRENT_SCHEMA_VERSION = 3` (`max_supported_schema_version = 3`) avec colonnes étendues sur `projects`, `actions`, `object_records`, `restore_imports`, tables `STRICT` `settings`, `security_policies`, `secret_references` (métadonnées et `SecretRef` opaque uniquement, zéro octet secret), `guard_configs`, `subject_suspensions`, `alerts`, `approval_resolutions`, `retention_purges`, `restore_manifest_records`, et helper `apply_pending_migrations_for_restore` pour l'upgrade des snapshots restaurés.
- **Projets, Réglages Q-15/Q-12, Politiques, Guard, Sujets, Secrets & Alertes (`projects_settings.rs`, `policies_secrets.rs`, `commands.rs`, `store.rs`)** : DAO et mutations atomiques pour `CreateProject`/`ReviseProject`/`ListProjects`/`GetProject` (validation des chemins racines/dépôts), `ReadSettings`/`SetSettings` (validation Q-15 `ControlReserveIncoherent` synchronisée avec `capacity_pools`, préavis >= 24 h et alerte lors du raccourcissement de rétention Q-12), `SetPolicy`/`ReadPolicySummary`, `ConfigureGuard`, `SuspendSubject`/`ResumeSubject`/`RevokeSubject` (`CapabilityDenied/SUBJECT_SUSPENDED` et `CapabilityDenied/SUBJECT_REVOKED`), `SetSecretReference`/`RevokeSecretReference`/`GetSecretReferenceStatus`, `ListAlerts`/`AcknowledgeAlert`, et propagation `StorageCorrupt` + `RecoveryInProgress` en `read_only_recovery`.
- **Recovery & Contrôle d'actions (`recovery_ops.rs`, `commands.rs`)** : `InspectRecovery`, `ReconcileAction` (vérification epoch/fence/preuve et déblocage de `workflow_runs` + levée de `recovery_scope_freezes` avec backfill du reçu dans la même transaction), `ResolveActionOutcome` (laisse `outcome_unknown` et émet atomiquement `RecoveryDecisionRecorded` + `EffectOutcomeResolved`), `ResolveActionApproval` (approbation humaine stricte sur `approval_scope` et `payload_digest` exacts), et correction `wal_bytes_from_checkpoint` (`writer.rs`) garantissant la borne WAL physique <= 33 MiB sous lecteur maintenu.
- **Backup / Restore / Manifeste 0600 / Rétention Q-12 (`restore.rs`, `events.rs`, `fs_sync.rs`)** : manifeste privé de maintenance `0600` (`history` + `.jsonl` append-only) lorsque la base source est corrompue ou non inscriptible, recherche idempotente et import en `restore_manifest_records`/`restore_imports`, neutralisation obligatoire des anciens exécuteurs (`RestorationBlocked` sans ligne `restore_imports`), capsule delta complète (`actions`, `action_dispatches`, `receipts`, `tombstones` d'objets/reçus/événements/révocations, `inbox`, budgets/coûts + gel sélectif des scopes d'exécution), acceptation des bases source `stopped` pour restore offline, nouvelle `authority_generation` + `stream_id` avec rejet `STALE_AUTHORITY_GENERATION` avant lookup, et rétention `unleash.retention.default.v1` Q-12 (`execute_retention_purge` + `PRAGMA wal_checkpoint(TRUNCATE)`).
- **Vérification complète après la dernière édition** : les 6 nouvelles suites `T-F018-002`, `004`, `005`, `007`, `009`, `010`, l'ensemble de `unleash-store` et du workspace (`cargo test --workspace --all-features` : 218 passés, 0 échec, 0 ignoré), `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`, et `cargo deny check` sont tous verts.
- 2026-11-17T22:00:18Z | vérification | t01b → verifier indépendant (`pro`) sur `/Volumes/personal_folder/Unleash/.claude/worktrees/g0002-m1-t01b`
- 2026-11-17T22:10:32Z | vérification | t01b verifier `pro` : refusé — [BLOQUANT][REQ-REC-007] Actions déjà dans le snapshot (ex. `prepared`) exécutées post-snapshot exclues du delta et de la capsule : `collect_snapshot_baseline` (`crates/unleash-store/src/restore.rs:837-846`) ne mémorise que `action_id` dans `snap_actions` et `collect_source_delta` (`restore.rs:1128-1132`) ignore inconditionnellement toute action présente dans `baseline.actions`. Une action `prepared` dans le snapshot puis exécutée ensuite conserve donc `state = 'prepared'` dans la base restaurée sans entrée dans `capsule.actions` ni réconciliation préalable, violant `F018/technical-design.md:31`, `F018/acceptance.md:18`, `F018/tests.md:13`, `failure-recovery.md:86` et `storage-model.md:124`. (`t_f018_007_capsule_restore.rs` ne couvre pas non plus ce scénario.); [BLOQUANT][REQ-REC-007] Levée automatique des gels de scope sans disposition explicite : `tx_reconcile_action` (`crates/unleash-store/src/recovery_ops.rs:708-723`) et `tx_resolve_action_outcome` (`recovery_ops.rs:850-863`) appellent `dispose_scope_freezes_if_clear_tx` (`recovery_ops.rs:378-417`), qui passe `recovery_scope_freezes.state` à `'disposed'` avec `disposition_receipt_id = NULL` dès qu'aucune ligne locale de `actions` dans le scope n'est en état non terminal sans disposition. Cela contredit `F018/technical-design.md:31`, `failure-recovery.md:86` et `storage-model.md:124` (un scope contenant une action, un dispatch, un receipt ou une consommation d'événement postérieurs au watermark reste gelé jusqu'à disposition explicite, même lorsque ces actions sont classées) ; `t_f018_007_capsule_restore.rs:712-753` teste et impose ce comportement erroné.; [BLOQUANT][REQ-REC-007, REQ-REC-009] Actions post-snapshot sans parent dans le snapshot ignorées à l'import et absentes d'`InspectRecovery` : `restore.rs:2062-2065` saute toute action pour laquelle `action_parents_present_in_target` (`restore.rs:1517-1585`, ex. `workflow_runs` ou `invocations` créé post-snapshot) retourne `false`, ce qui exclut aussi ses `action_dispatches` (`restore.rs:2167-2195`) et `budget_reservations` (`restore.rs:2314-2343`). Parallèlement, `inspect_recovery_conn` (`crates/unleash-store/src/recovery_ops.rs:1292-1379`) et `RecoveryReport` (`recovery_ops.rs:242-264`) ne lisent ni `capsule_object_hash` ni `capsule.actions`/`capsule.dispatches`, omettant les items et provenances d'actions absentes du snapshot exigés par `F018/technical-design.md:31` et `F018/interfaces.md:36`.; [BLOQUANT][REQ-REC-010] Purge Q-12 non atomique / I/O disque dans transaction SQL et `wal_checkpoint(TRUNCATE)` absent de `CommandMutation::PurgeHistory` : `tx_execute_retention_purge` (`crates/unleash-store/src/events.rs:1080-1102`) passe directement `object_records.state = 'tombstone'` (sans passer par `'deleting'` et `object_deletions.prepared`) et exécute `fs::remove_file` + `sync_parent_dir` avant la fin de transaction (`C1BeforeCommandCommit` à `commands.rs:1054` / limite WAL à `store.rs:487`), exposant à une suppression physique si la transaction SQL rollbacke (`F018/technical-design.md:35`, `storage-model.md:94-95, 103`, `sqlite-design.md:108`). En outre, `CommandMutation::PurgeHistory` via `Store::commit_command`/`commit_command_async` (`commands.rs:2030-2058`, `store.rs:485-503`) ne lance pas `PRAGMA wal_checkpoint(TRUNCATE)` (contrairement à `Store::execute_retention_purge` à `store.rs:1635`) et laisse `wal_checkpoint_truncated = 0` (`events.rs:1169`), en écart avec `sqlite-design.md:12` et `storage-model.md:81`.; [MOYEN][REQ-REC-005] Idempotence et provenance `RestoreBackup` : `execute_restore_backup` (`crates/unleash-store/src/restore.rs:1660-1677`) et `ensure_source_restore_tracking` (`restore.rs:682-703`) ne court-circuitent un retry de même `(actor_id, command_id, command_digest)` que sur `state == Blocked`, permettant une réexécution/réallocation sur `state == HandedOver` au lieu de rejouer le résultat ou de rejeter `STALE_AUTHORITY_GENERATION`. De plus, `restore.rs:1984-2004` insère le reçu `RestoreBackup` dans `command_receipts` de la base restaurée sous `target_auth_s` au lieu de `src_auth_s`, altérant la lignée historique d'origine (`sqlite-design.md:30`, `F018/interfaces.md:34`, `storage-model.md:126`).; [CONFORME] Gates & hygiène Rust/dossier : `git status -sb` propre sur `task/g0002-m1/t01b` (19 fichiers uniquement sous `crates/unleash-store/`, commit `270738e94521357d5abfdf31c63136ba3ed9a9f4`), aucune modification sous `apps/gui-renderer/` (`apps/gui-renderer/dist/` présent, `diff --exit-code` vert sur `generated` et `generated-gui`), `cargo fmt --check`, `cargo clippy -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc`, `cargo deny check` et `validate.py` (`0 errors, 0 warnings`) tous verts ; `cargo test --workspace --all-features` vert (`TOTAL passed=218 failed=0 ignored=0`) incluant `t_f018_002/004/005/007/009/010` sous `/tmp` ; 0 `unwrap`/`expect`/`panic!`/`todo!`/`unimplemented!`/`dbg!` hors tests, 0 `sleep` de synchronisation en tests, `#![forbid(unsafe_code)]` strict hors `unleash-platform` et `unleash-process-host` ; logique persistée dans SQLite / manifeste 0600 (seul `HashMap` transitoire local à `tx_commit_command` à `commands.rs:849`), rejets `STALE_AUTHORITY_GENERATION` avant lookup et `RestorationBlocked` sans ligne `restore_imports` vérifiés.

- 2026-11-18T13:47:20Z | reprise | Louis autorise ce fil Codex2 à assurer le rôle de développement pour Unleash. Le programme g0000-v1 et le jalon g0002-m1 sont repris dans les checkouts existants ; root 01a1eeb2-a996-7291-9f6d-1e99f6534683. La configuration du compte historique reste protégée.
- 2026-11-18T13:47:20Z | préservation | `restore.rs` du checkout principal est conservé dans le stash `138cc225aef2ffd6306b298be83c86f02436c5b3`. Le test hors dépôt de `g0002-m1-t01b-freeze-fix` est à lire pour reprendre son intention. Les fichiers originaux sont conservés pendant les corrections.
- 2026-11-18T13:47:20Z | délégation | t01a → `/root/m1_broker` (`01a1eee4-862e-7de3-b455-ae83c91f75c3`, parent root Codex2), systems-implementer, Sol ultra pour les frontières d’autorisation et dispatch. Écriture exclusive dans `.claude/worktrees/g0002-m1-t01a`. Tests et remise SHA avant intégration.
- 2026-11-18T13:47:20Z | délégation | t01b → `/root/m1_store` (`01a1eee5-0820-74c1-b9cb-56f44234a662`, parent root Codex2), systems-implementer, Sol ultra pour le delta SQLite et la reprise. Écriture exclusive dans `.claude/worktrees/g0002-m1-t01b`. `T-F018-007` d’abord, puis rapport, purge et reçu de restauration.
- 2026-11-18T13:47:20Z | appuis | `/root/m1_broker/broker_review` (`01a1eee5-b742-7751-8a18-e8195f137ad9`, parent t01a, Codex2, Sol high) relit le WIP du broker. `/root/m1_store/q12_review` (`01a1eee6-c038-76f1-8a27-832a97e368c1`, parent t01b, Codex2, Terra ultra) examine Q-12. Lecture seule, aucun checkout créé.
- 2026-11-18T13:53:00Z | tests M0 rejoués | Sous macOS arm64, à 7a9e735, build --locked --offline de unleash-cli/unleash-daemon et 2 tests e2e_m0_daemon_cli/e2e_m0_surfaces verts (1 + 1, zéro échec). Limite : la suite surfaces passe par les clients et le rendu de test.
- 2026-11-18T13:53:00Z | t02 | Worktree local .claude/worktrees/g0002-m1-t02 et branche task/g0002-m1/t02, base goal/g0002-m1@7a9e735. Le snapshot privé bf38abd (intégration locale 7c0c35d) fournit l’API SQLite pour le câblage IPC. Ce snapshot attend les corrections et l’acceptation de t01b.
- 2026-11-18T13:53:00Z | préflight worktree | Avant création, 7 checkouts dans Git. du -skx mesure 13 128 565 760 octets alloués dans le dépôt, le cache Unleash local existant et le répertoire des worktrees Antigravity référencés. 8 checkouts après création ; fermeture t02 après intégration, gates réussies et arrêt du writer.
- 2026-11-18T14:12:16Z | t02 | `/root/m1_ipc` (`01a1eeef-1933-7643-93c9-0e1c6bc9a00d`, parent root Codex2), Terra ultra, writer du checkout t02. Appui contractuel RO `/root/m1_ipc/read_contracts` (`01a1eef0-0fc5-7470-8d2a-84009c30e34e`, parent t02), Terra ultra. Première réception `1d86009` + `3072781` ; validation du candidat consolidé encore requise.
- 2026-11-18T14:12:16Z | aperçu | `1324fe8` sur la branche du goal. README utilisateur et TUI lancé sans jeux d’essai. T-F015-005 rouge sur fixture puis vert ; 12 tests TUI, clippy TUI, rustdoc, fmt et deux E2E réels vérifiés. Essai daemon/CLI + TUI en pseudo-terminal sur macOS arm64 : projet, mission, snapshot avec watermark, connexion réelle, sortie q et arrêt propre. La relecture indépendante m1_auth accepte le changement et relève l’aide résiduelle de démonstration.
- 2026-11-18T14:12:16Z | arbitrage auth | Appui RO `/root/m1_auth` (`01a1eef5-0936-70e1-a206-03a8e4f4e108`, parent root Codex2, Sol ultra). La mention Hello.client_kind ne suffit pas. Credential administratif éphémère lié au daemon, transport Rust uniquement. t02 possède protocole/plateforme/daemon/client sur les fichiers liés à cette évolution, root possède le dossier. Strict reste soumis à qualification OS ; préparé, tests UDS et trace de refus requis.
- 2026-11-18T14:12:16Z | restauration | `bf38abd` ajoute le cas action préparée dans le snapshot dont la révision a avancé ensuite. `4c6055c` fournit la disposition de gel interne, la provenance de capsule et les snapshots IPC typés. Ces résultats attendent la revue de t01b incluant la purge ; les stashes et worktrees hérités restent conservés jusqu’à réconciliation.
- 2026-11-18T14:17:06Z | correction | Aide clavier épurée dans deea4ab. Régression ouverte depuis le vrai état TUI, rouge sur 100 000 événements fictifs puis verte.
- 2026-11-18T14:17:06Z | dossier | sync.py, regen.py et validate.py joués via uv avec jsonschema. 0 erreur, 0 avertissement, 412 checksums, 394 fichiers. Contrat Hello testé par validation de neuf cas de forme.
- 2026-11-18T14:30:52Z | intégration t01a | Intégration locale t01a 08e62c0 dans goal/g0002-m1 par 6bcbe9f, sans conflit. Commandes réellement exécutées sur macOS arm64 avec CARGO_TARGET_DIR local g0002-m1-acceptance : cargo fmt --all -- --check ; cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings ; cargo test --locked --offline --workspace --all-features --quiet : 249 PASS, 0 échec, 0 ignoré, 85 sorties de suites/doctests ; RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps ; cargo deny check : advisories/bans/licenses/sources ok, avertissements de doublons et licences non rencontrées ; uv run --offline --with jsonschema python tools/design-package/validate.py . : 0 errors, 0 warnings, 412 checksums/394 fichiers/27 schémas. Portée : broker/double seulement, durabilité SQLite et EXT-GUARD à qualifier par t02. Clôture ouverte : après confirmation de libération par implémenteur et vérificateur, retrait du lien target exact puis git worktree remove t01a renvoie Resource busy (255). Git a retiré son entrée, mais 453 fichiers/63 répertoires subsistent physiquement, sans .git ni symlink. lsof ciblé ne trouve aucun consommateur (couverture incomplète sur un montage Time Machine distinct). Cache t01a préservé à 9 121 744 Kio mesurés 2026-11-18T14:23:24Z ; nettoyage différé jusqu’à réconciliation de la fermeture physique. Owner root/integrator, prochaine reprise sur le refus SMB exact, aucune suppression forcée/récursive ni métadonnée modifiée.
- 2026-11-18T14:39:59Z | parallélisme | Sur demande de Louis, t03a E2E restauration démarre indépendamment des writers SQLite t01b et IPC t02. /root/m1_auth (01a1eef5-0936-70e1-a206-03a8e4f4e108, parent root Codex2) reprend un mandat tests borné. Branche privée task/g0002-m1/t03-e2e dans le checkout principal réutilisé, aucun nouveau worktree. Les SHA privés ne valent pas acceptation. Le writer rend le checkout après son commit et ses preuves ; t03 de clôture reste pending.
- 2026-11-18T14:39:59Z | nettoyage | Cache reconstructible t01a retiré après le dernier consommateur, 9 121 744 Kio mesurés avant, chemin absent après, cargo clean rapporte 87 222 fichiers et 10,8 GiB logiques. 7 checkouts Git, t01a absent du registre. Dossier physique t01a toujours ouvert après EBUSY. Gel de création pendant la mesure SMB.
- 2026-11-18T14:39:59Z | validation | b29d2fa évite la descente dans les préfixes exclus. Deux régressions rouges puis vertes et validate.py 0 erreur, 0 avertissement avec 394 fichiers et 412 checksums.
- 2026-11-18T14:53:02Z | délégation | t01a-journal → /root/m1_broker (01a1eee4-862e-7de3-b455-ae83c91f75c3, parent root Codex2), Sol ultra. Branche task/g0002-m1/t01a-journal, worktree dédié sous .claude/worktrees, base goal@06c3db2 + type 109b937 (cherry-pick af9a56a). Les writers SQLite et IPC gardent leurs lots. Clôture après gates et intégration.
- 2026-11-18T14:53:02Z | capacité | Après fin des consommateurs, ancien profil général target/debug retiré (11 915 040 Kio alloués avant, 90 819 fichiers générés, aucun des trois sous-targets actifs touché). Total mesuré avant nouveau checkout : cache 19 168 688 Kio, dépôt 568 567 Kio et anciens worktrees Antigravity 797 880 Kio, soit 21 027 978 240 octets alloués. 7 checkouts Git avant, 8 après.
- 2026-11-18T14:53:02Z | E2E restauration | t03a commit privé 6b5e86e. Vrais binaires et fmt verts. Test rouge sur le reçu post-snapshot introuvable après bascule ; capsule présente, ancienne lignée refusée, aucune nouvelle mutation/dispatch et reçu pré-backup historique. Agent a rendu le checkout principal. t01b corrige le reçu, test fort conservé.
- 2026-11-18T14:53:02Z | renderer | pnpm install --frozen-lockfile --offline, typecheck, lint, 7 tests Vitest sur 4 fichiers et Vite build sortis 0. Vite avertit de la taille du bundle ; rendu navigateur natif hors de cette preuve.
- 2026-11-18T15:25:59Z | acceptation partielle M1 | d82edeb vérifié par /root/m1_integration : 5 daemon/IPC et 16 Store passés, même reçu post-snapshot historique et ancien pin refusé, zéro dispatch. Fusion locale 4d0bdf0, branche privée t03-e2e retirée, checkout principal réutilisé. Lint E2E corrigé à 1df24fa sans modifier les oracles.
- 2026-11-18T15:25:59Z | gates | 4c3ce59, macOS arm64, fmt et clippy -D warnings OK, 284 tests workspace passés sur 105 suites, zéro échec/ignoré, rustdoc -D warnings OK, deny advisories/bans/licences/sources OK, dossier 0 erreur/0 avertissement. Inclut refus en portée de reçu sans provenance (4ebc5ee) et DTO fermé (66ceca9). Raccordement du port et acceptation M1 encore ouverts.
- 2026-11-18T15:25:59Z | suivi worktree | Ancien Antigravity swarm-m1-worker-1-004b2259 physiquement absent après git worktree remove (160 908 Kio alloués avant), entrée Git prunable encore présente car .git/worktrees renvoie Resource busy sur SMB, y compris un nouvel essai ciblé. Worker 2 reste physiquement et dans Git en attendant résolution du même accès. Worker 3 porte freeze-fix à conserver. ROOT reprend la clôture après levée du verrou SMB ; aucune force ni prune global.
- 2026-11-18T15:25:59Z | remise broker journal | 852ef98 prêt, 78 tests + 1 doctest verts, fmt/clippy/doc ciblés et revue indépendante intra-instance. Les phases et l’ID ne sont pas une preuve de reprise SQLite interprocessus. /root/m1_broker a libéré le writer et le cache.
- 2026-11-18T15:39:39Z | intégration t01a-journal / IPC | Merges locaux sans conflit de 852ef98 (identités stables d’évaluation et reprise bornée du broker) et d5906a1 (DTO CreateProject fermé), candidat 3c72f7b. Premier workspace interrompu sur T-F001-008 ; contrôle no-fail-fast : 297 PASS, 1 FAIL, 105 suites, zéro ignoré. Cause : le test polyglotte envoyait un champ root anciennement ignoré. Correction indépendante IPC 3c57b3e cherry-pickée en 45a41e2 : CreateProject fermé, ReviseProject pour racine/source, GetProject relu, sentinel .claude et sources Python/TS vérifiées inchangées. Sur 45a41e2 : cargo fmt --all -- --check, cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings, cargo test --locked --offline --workspace --all-features --no-fail-fast --quiet : 298 PASS, 0 FAIL/ignored/filtered, 105 suites, tous exit0. RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps vert sans warning, cargo deny check exit0 avec 44 en-têtes warning duplicate/license-not-encountered et zéro error, advisories/bans/licenses/sources ok ; uv run --offline --with jsonschema python tools/design-package/validate.py . : 0 errors, 0 warnings (412 checksums, 394 fichiers, 27 schémas). Ces trois dernières preuves sur 3c72f7b sont réutilisées pour l’unique fichier de test modifié. Environnement macOS arm64, CARGO_TARGET_DIR local g0002-m1-acceptance. Portée acceptée : intégration locale du broker journal et fermeture CreateProject, M1 reste in_progress. Après libération du writer et vérification de WIP/commit unique/ignorés nuls, worktree .claude/worktrees/g0002-m1-t01a-journal retiré une seule fois sans force, puis branche supprimée ; absence physique et absence du registre Git vérifiées 2026-11-18T15:38:56Z. Taille allouée avant retrait 10 210 Kio ; aucun cache partagé touché. Anciennes anomalies EBUSY hors périmètre conservées.
- 2026-11-18T15:41:38Z | raccordement broker | /root/m1_broker (01a1eee4-862e-7de3-b455-ae83c91f75c3, Sol ultra), reprend brièvement le checkout principal sur task/g0002-m1/retry-bound depuis 9db7d93. Writer unique jusqu’au commit ciblé. Le journal Authorization doit porter l’échéance UTC calculée par le broker avant append, figée sur rejeu. t02 conserve l’adaptateur, t01b le writer, M2 ses flux. Aucun nouveau worktree.
- 2026-11-18T15:59:56Z | checkpoint broker / mission | Checkpoint local depuis 38df6f2 : merges --no-ff de ea94f9e (borne durable des réévaluations, backoff stable) et b8624df (DTO mission/stop fermés), sans conflit, candidat df68db3bf4016ef3591cc1b8bbb581f76804730f. b8624df comprend cd5343c (payloads query fermés) ; diff final limité aux cinq fichiers broker/IPC/tests, aucun nouveau Store, Cargo ou contrat documentaire. Provenance du test 3c57b3e déjà intégré conservée. Exécuté sur macOS arm64 avec sous-target local g0002-m1-acceptance : cargo fmt --all -- --check ; cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings ; cargo build --locked --offline -p unleash-cli -p unleash-daemon, tous exit0 sans warning. Premier cargo test --locked --offline --workspace --all-features --no-fail-fast --quiet : 298 PASS/1 FAIL, 105 suites, zéro ignoré/filtré ; seule cible process_host_runtime en échec. Limite du premier reçu : la synthèse de sortie conservait le nom de cible sans le panic antérieur. Réexécution ciblée cargo test --locked --offline -p unleash-process-host --test process_host_runtime -- --nocapture : 10 PASS ; second workspace complet aux mêmes entrées : 299 PASS, 0 FAIL/ignored/filtered, 105 suites, exit0. Le premier échec intermittent reste observé, cause non établie ; aucune source ni assertion affaiblie pour le faire passer. RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps : exit0 sans warning. Cargo-deny et validation du dossier réutilisés, dépendances et sources du paquet inchangées dans ce checkpoint. Branche privée task/g0002-m1/retry-bound supprimée sans force après vérification du SHA ea94f9e et inclusion dans HEAD ; aucun worktree ou cache touché. Acceptation partielle de checkpoint, M1 reste in_progress avec sa réserve process-host et ses lots Store/IPC distincts.
- 2026-11-18T16:13:47Z | raccordement durable | t01b `/root/m1_store` (01a1eee5-0820-74c1-b9cb-56f44234a662, Sol ultra) livre eafba9f sur son worktree existant. 13 tests broker ciblés et clippy Store verts à ce SHA, dont V004→V005, C1/C3/C4, ancien fence avant rejeu/observation et refus de cache non attesté. t02 `/root/m1_ipc` (01a1eeef-1933-7643-93c9-0e1c6bc9a00d, Terra ultra) livre 2e91c06 avec 5 tests broker, dont un vrai abonné Unix reçoit le curseur SQLite après succès, annulation du futur ou erreur C3 après commit. Aucune qualification d’un producteur runtime à ces SHA.
- 2026-11-18T16:13:47Z | arbitrage RequestBackup | `RequestBackup` fournit la première action réelle du parcours M1. DTO fermé vide, agrégat BackupId non nul, révision 0, Manual et couverture db_and_objects. t01b réserve job, reçu et ActionId dans sa transaction, puis lie cause/dispatch à la lignée courante, vérifie le claim unique et engage pin avant I/O. t02 possède le producteur et la vérification admin globale, le résultat observable et la mise à l’arrêt des tâches détachées. TTL du cache nul dans cette composition. Un outcome inconnu ne crée aucun second dispatch. Pas de nouveau worktree.
- 2026-11-18T16:13:47Z | sauvegarde sans écrasement | Appui writer sur le principal task/g0002-m1/backup-target, parent root Codex2, `/root/m1_broker` (01a1eee4-862e-7de3-b455-ae83c91f75c3, Sol ultra). API de sauvegarde actuelle, feuille créée exclusivement en 0700 après barrière, refus d’une cible préexistante. 10f1fbe livré : 47 tests Store, dont 4 de destination et 2 de backup/restore, fmt/clippy/doc rapportés verts ; revue indépendante par lecture. Symlinks ancêtres hérités sur API interne, racine de sauvegarde gérée contrôlée au raccordement. Principal propre rendu sur 7fe044b. Intégration après replay ciblé.
- 2026-11-18T16:13:47Z | process-host | `/root/m1_auth` (01a1eef5-0936-70e1-a206-03a8e4f4e108, Sol ultra) a relu les cas de process_host_runtime. Cause du premier échec indéterminée. Deux synchronisations manquantes observées : acquittement serveur avant rotation du secret, écriture PTY durable avant lecture du spool. Correction ciblée prévue sans allonger les délais ni changer le runtime.
- 2026-11-18T16:26:22Z | stabilité process-host | Relève writer unique du principal par `/root/m1_auth` (01a1eef5-0936-70e1-a206-03a8e4f4e108, parent root Codex2, Sol ultra) après dd269a1. 9b33b60 limite le diff au banc F011, acquittement avant rotation et preuve par lecture du spool avant kill dans le budget existant. Tests 003 et 006 verts individuellement, cible 10/10, fmt/clippy/diff verts. Cause du passage rouge initial inconnue. Writer principal rendu.
- 2026-11-18T16:26:22Z | nettoyage fixture process-host | Host orphelin PID 80502, fils zombie 80507, depuis 16:54:57 CET, exécutable du sous-target d’acceptation, cwd du test et socket de la fixture sp-dmn. Aucun enfant actif et pas de preuve du point exact d’échec. SIGTERM ciblé après nouveau contrôle identité ; les deux PID sont ensuite absents. Seul l’index spool résiduel de 441 octets sans consommateur et ses trois répertoires exacts ont été retirés, après lecture des compteurs. Aucun autre processus touché.
- 2026-11-18T16:26:22Z | CLI de sauvegarde | t02 a remis le seul périmètre unleash-cli au ROOT. f3bcd3e sur task/g0002-m1/backup-cli propose backup request et backup show, IPC seul, reprise explicite avec ID et lignée d’origine, affichage distinct du reçu. TDD rouge vérifié avant l’ajout puis 5 tests CLI verts, fmt/clippy/doc/diff verts. Branche privée jusqu’au parcours composé réellement exercé. t02 a vérifié GetBackupManifest sur réservation, où manifeste/digest restent null.
- 2026-11-18T16:26:22Z | arrêt et réservation | cebaa9e ajoute la garde de drainage et valide qu’une phase C3 bloquée interdit une nouvelle autorité jusqu’à sa libération (5 tests broker et 3 arrêts/autorité verts). Essai avec vraie sauvegarde encore ouvert. t01b b187b1c ajoute réservation et claim SQLite, vues/liaison de preuve, 3 tests et clippy ciblés verts. Exécution physique sous dispatch et collecte d’observation en cours.
- 2026-11-18T16:35:52Z | checkpoint backup / process | Checkpoint limité depuis 03afbc1 : revue des diffs 10f1fbe (feuille de backup privée réservée par mkdir exclusif, préexistants intacts, collision C11a conservée) et 9b33b60 (barrières IPC et marqueur spool avant SIGKILL). Replays indépendants avant commits de merge : cargo test --locked --offline -p unleash-store --test t_f002_010_backup_destination --test t_f002_010_backup_restore, 4+2 PASS ; cargo test --locked --offline -p unleash-process-host --test process_host_runtime -- --nocapture, 10 PASS. Merges --no-ff signés sans conflit 1c010ca et d2f3a156f42bff75d9b4d3cdedc61082fc0bc9a8 ; diff commun limité aux trois fichiers attendus. Sur d2f3a15, macOS arm64, CARGO_TARGET_DIR local g0002-m1-acceptance : cargo fmt --all -- --check ; cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings ; cargo build --locked --offline -p unleash-cli -p unleash-daemon ; cargo test --locked --offline --workspace --all-features --no-fail-fast --quiet : 303 PASS, 0 FAIL/ignored/filtered, 106 suites ; RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps. Toutes ces commandes sortent 0, zéro warning/error. Les 16 replays ciblés sont inclus dans le passage complet, pas ajoutés au compte de 303. Dépendances et dossier inchangés : preuves cargo-deny et validation du paquet réutilisées. Branches privées backup-target et process-test-sync retirées par git branch -d après inclusion et libération confirmées ; refs absentes vérifiées par show-ref. Anomalie du retrait : Git a signalé deux Resource busy sur .git/config malgré exit0. Réconciliation RO : aucune clé branch.* restante pour ces deux noms, sans réécriture manuelle ou retrait répété. Aucun worktree/cache touché, f3bcd3e et lots Store/IPC en cours exclus. Acceptation limitée à ce checkpoint, M1 reste in_progress.

- 2026-11-18T16:44:44Z | checkpoint nominal RequestBackup / CLI | Depuis goal/g0002-m1@8edb99b propre, merges --no-ff du nominal figé 2e71e43 (Store 1802e91, journal/hub/drain et producteur) puis CLI f3bcd3e, sans conflit, HEAD technique 85c1aa62385c693ae77a73e6a2fef7eafc40c4b0. Sur macOS arm64, CARGO_TARGET_DIR=/Users/louis/Library/Caches/unleash/target/g0002-m1-acceptance : cargo fmt --all -- --check ; cargo clippy --locked --offline -p unleash-daemon -p unleash-cli --all-targets --all-features -- -D warnings ; cargo build --locked --offline -p unleash-cli -p unleash-daemon ; cargo test --locked --offline -p unleash-daemon --test t_m1_request_backup_ipc : exit0 pour les quatre commandes, 1 PASS/0 FAIL/0 ignored, aucun avertissement. Smoke indépendant des vrais binaires debug/unleashd et debug/unleash dans un TemporaryDirectory local privé, daemon --data-root <privé>/data --rendezvous-dir <privé>/rdv --foreground --ready-json ; CLI --socket <privé>/rdv/daemon.sock --json backup request --backup-id <UUID>, puis backup show <UUID> jusqu’à completed : reçu Accepted, manifeste publié égal au manifest.json physique, feuille 0700 et manifeste 0600. Rejeu request avec --command-id et --authority-generation d’origine : même réponse entière, un seul chemin ; lecture SQLite avant arrêt confirme une réservation, un job et un dispatch, job complete/action observed_success. daemon stop reçoit stop_outcome=complete sans service retenu/inconnu, processus exit0 et socket retiré ; temporaires entièrement nettoyés. Premier smoke : contrôle Python SQLite readonly supplémentaire après arrêt en erreur unable to open database file ; cause non qualifiée, aucun changement produit. Scénario complet rejoué exit0 avec oracle d’arrêt événement CLI + processus + socket ; persistance stopped après arrêt non vérifiée par ce smoke. Périmètre technique local seulement : workspace complet/rustdoc/deny/dossier non rejoués à ce checkpoint ; C11 et cas blocked complémentaires restent ouverts, aucune acceptation M1 globale. Branches t01b/t02/CLI conservées, aucun worktree/cache retiré, aucun dev/push.

- 2026-11-18T17:14:53Z | checkpoint durable sauvegarde | Principal goal/g0002-m1@9d9ceb1, WIP suivi nul et preuve non suivie .claude/evidence préservée. Merges --no-ff figés c7445e023ca947a32645107421f3d13b507859d7 puis 637242e sans conflit, HEAD technique aa5bd7f498f21a6ea3aadb65feea83769bed2808 ; aucun HEAD ultérieur Store/IPC/M2 ni a7713c inclus. macOS arm64, sous-target local g0002-m1-acceptance : cargo fmt --all -- --check ; cargo test --locked --offline -p unleash-daemon --test t_m1_request_backup_ipc (8 PASS, dont strict avant dispatch) ; cargo test --locked --offline -p unleash-store --test t_f018_013_backup_request --test t_f018_012_broker_phases --test t_f002_010_backup_destination --test t_f002_010_backup_restore --test t_f002_005_migrations --test t_f002_001_atomic_commit (13+14+4+2+4+3=40 PASS, preuve AuthorizationDenied broker requise et simple denied refusé) ; cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings ; cargo build --locked --offline -p unleash-cli -p unleash-daemon ; cargo test --locked --offline --workspace --all-features --no-fail-fast (347 PASS, 0 FAIL/ignored/measured/filtered, 109 suites) ; RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps. Sept commandes exit0, aucun avertissement ; les 48 ciblés sont inclus dans les 347. Entrées Cargo/dossier contractuel/manifest/CHECKSUMS inchangées depuis 9d9ceb1 : deny et validateur non rejoués, preuves antérieures réutilisables à ces entrées. Réserve de cohérence documentaire signalée à root : V007 block_reason et nouveaux champs GetBackupManifest action_state/blocked_reason/authority_generation/lineage_status nécessitent réconciliation des autorités, distincte du passage du validateur. Acceptation technique locale seulement ; finitions StorageCorrupt et manifeste privé, ainsi que cas complémentaires, restent ouvertes. Ancienne sonde SQLite readonly post-stop inchangée et non requalifiée. Logs de ce passage, 63 875 octets dans .claude/evidence/g0002-m1/checkpoint-durable-20261118/, conservés pour examen root, suppression après dernier consommateur ; aucune preuve préexistante retirée. Aucun nettoyage de branche/worktree/cache, aucun dev/push ; principal rendu après ce reçu.
- 2026-11-18T17:37:36Z | clôture des preuves aa5bd7f | ROOT a examiné les sept sorties, retrouvé 347/109 et 8/40 aux ciblés sans échec, puis confirmé zéro lecteur du pack. Retrait exact de 63 875 octets logiques de logs et absence du chemin vérifiée. Les résultats, commandes et limites du checkpoint restent dans l’entrée précédente. Les preuves actives t01b/t02 restent en place.

- 2026-11-18T18:09:10Z | candidat final technique M1 | Principal b60b5d1, seul writer intégrateur ; preuves non suivies préservées. Prévisualisation git merge --no-ff --no-commit fe47bc760f84903387ea4acbd6111145a8ac9fff (inclut 872bad3), sans conflit puis relecture. GO limité RO m1_auth reçu sur les deux gardes (aucun Cargo par ce vérificateur) avant commit de merge c03273c3c61ceadab277e02e3e791ec4b755472a : preuve armée avant écriture, garde socket dev/inode avant hook/chmod/validation, remplacements étrangers préservés. Limite acceptée : échec de la première symlink_metadata après bind fermé sans service exposé, pas de retrait garanti d’un inode non attribué. macOS arm64, CARGO_TARGET_DIR local g0002-m1-acceptance : cargo fmt --all -- --check ; cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings ; cargo build --locked --offline -p unleash-cli -p unleash-daemon ; cargo test --locked --offline -p unleash-platform --lib bind_cleanup_tests (2 PASS,1 filtered) ; cargo test --locked --offline -p unleash-daemon --lib proof_cleanup_tests (2 PASS,20 filtered) ; cargo test --locked --offline -p unleash-daemon --test t_m1_corrupt_diagnostic --test e2e_m1_corrupt_start --test t_m1_request_backup_ipc (4+1+8=13 PASS) ; cargo test --locked --offline -p unleash-store --test t_f018_014_maintenance_manifest --test t_f018_015_open_classified (5+3=8 PASS) ; cargo test --locked --offline --workspace --all-features --no-fail-fast (369 PASS,0 FAIL/ignored/measured/filtered,114 suites) ; RUSTDOCFLAGS=-D warnings cargo doc --locked --offline --workspace --no-deps. Exit0 sans warning pour ces neuf commandes. Historique privé supérieur à 2 Mio : large_private_history_remains_restorable_and_diagnostic_stays_bounded passé dans workspace puis replay cargo test --locked --offline -p unleash-store --lib large_private_history_remains_restorable_and_diagnostic_stays_bounded,1 PASS/3 filtered. Les ciblés sont inclus dans les369, pas additionnés. cargo deny check initial exit2 : error[wildcard] crates/unleash-daemon/Cargo.toml:38 unleash-cli path sans version ; correction unique autorisée ROOT, version=0.1.0, commit2357de87105ca4c5d487e7ee290de518cd59dcc8. cargo metadata --locked --offline avant/après : graph/packages/versions/tests/features identiques sauf contrainte dev unleash-cli *→^0.1.0 ; Cargo.lock inchangé sha256 02e1492d0e654ffd6559ea1a4c43360e5694e54983c36fd4e6fc209a477972e8. Gates/tests c03273c réutilisés à ces entrées identiques, sans répéter workspace. Deny après correction exit0 advisories/bans/licenses/sources ok,44 warnings (41 duplicate,3 license-not-encountered), aucune règle desserrée. Dossier/CHECKSUMS/outillage identiques à b60b5d1 : validateur 0 errors de cette base réutilisé, non rejoué ici. Smoke final t02 fe47bc7 transmis et confirmé par ROOT, réutilisé après git diff --cached fe47bc7 --name-only -- crates apps Cargo.toml Cargo.lock rust-toolchain.toml : seul process_host_runtime.rs de test diffère ; aucune source produit compilée différente. Résultat reçu t02 : vraie CLI backup Accepted→completed/manifeste, puis corruption status/recovery sans IDs, watermark null, inventaire unknown, octets DB/WAL conservés, SIGTERM0 ; première sonde de forme JSON aplatie corrigée puis repassée. Ce smoke est reçu, pas réexécuté par intégrateur ; les E2E corruption/IPC ci-dessus sont réellement rejoués sur merge. Ancienne sonde SQLite readonly post-stop distincte et non requalifiée. Logs bornés conservés dans .claude/evidence/g0002-m1/final-m1/, rouge deny initial inclus pour diagnostic, dernier consommateur ROOT. Aucune publication/dev/push, retrait de branche/worktree/cache ni acceptation globale anticipée ; rapport M1 et clôtures t01b/t02 à ROOT.
- 2026-11-18T18:12:09Z | acceptation locale M1 | ROOT accepte la tranche interne M1 après relecture des gardes, test workspace 369/114, preuves F017/F018, smoke équivalent fe47bc7 et deny vert après contrainte dev CLI 2357de8. Rapport qualification/m1/exit.md. Préflight lecture CI GitHub HTTP 404, à revérifier après publication. Passation vers dev avec gates prévues.

- 2026-11-18T18:56:55Z | validation dev et publication | Rejeu exact sur dev 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0 (macOS arm64, Rust 1.94.1). fmt, clippy --locked --offline --workspace --all-targets --all-features -D warnings, build --locked --offline CLI/daemon, test workspace --all-features --no-fail-fast (369 OK, zéro échec, ignoré ou filtré, 114 suites), rustdoc -D warnings, cargo deny check (44 avertissements), validate.py (0 erreur, 0 avertissement), exit 0. Push normal origin dev et ls-remote exit 0 au même SHA. gh run list --repo Needdoliprane/unleash --branch dev --commit 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0 renvoie HTTP 404. CI distante non vérifiée.

- 2026-11-18T18:56:55Z | fin des consommateurs t01b/t02 | /root/m1_integration (01a1ef06-1fb2-7e11-accd-3629f7e8db56, parent ROOT Codex2) a qualifié les sources et supprimé par cargo clean les deux caches dédiés, 27 711 144 Kio alloués avant, absents après. df Data disponible +27 350 772 Kio sur cette plage. Deux commits ancêtres de origin/dev. t01b worktree absent physiquement et dans Git. t02 retrait normal exit255 EBUSY, registre Git passé de 7 à 5 entrées, résidu t02 de 5 997 Kio, 462 fichiers et 48 dossiers, sans .git ni symlink. Aucun consommateur attribué par lsof, couverture limitée par avertissement Time Machine. ROOT conserve le chemin et sa ref pour réconciliation lors d’une disponibilité SMB permettant la clôture.

- 2026-11-18T18:56:55Z | examen final des preuves locales | ROOT a examiné les sorties exactes final-m1 et t01b. Suite c03273c 369/114, ciblés corruption/IPC 13, manifeste 8, gardes 2+2, historique 1, format/clippy/build/doc verts. t01b 77/25 (déni), 271/84 (V7), 282/86 (candidat final 872bad3) sans échec, gates correspondantes vertes, limite de smoke GUI et preuve inode déjà consignée. Erreur deny wildcard reprise par 2357de8, nouveau deny vert. La recette et les limites sont dans l’entrée du candidat du 18:09:10Z et le rapport de qualification. Ces sorties locales sont acceptées, le résultat distant CI ne s’en déduit pas.

- 2026-11-18T19:05:19Z | clôture t01b | Ref task/g0002-m1/t01b absente, worktree exact absent Git et physique. Le résidu t02 et sa ref restent au ROOT.

- 2026-11-18T19:05:20Z | preuves locales retirées après acceptation | Synthèse et limites dans 93bc477. Aucun consommateur attribué aux deux packs exacts final-m1 et t01b. ROOT a retiré 26 logs, 1 365 900 octets logiques et 1 377 280 octets alloués avant retrait, absences vérifiées. Avertissement lsof sur le montage Time Machine pendant le contrôle, aucun match sur projet. Les résultats compacts, commandes et EV restent versionnés.

- 2026-11-18T19:29:09Z | renderer local sur l’arbre publié | Node v22.23.5, pnpm 10.34.9. Arbre renderer identique à dev@8598866 (3b498d3). Typecheck et lint exit0. Premier Vitest interrompu par ROOT après six minutes sans résultat en phase test (15 processus, lectures SMB). Rejeu pnpm run test --maxWorkers=2 --minWorkers=1 exit0 : 4 suites, 7 tests, zéro échec, diff ts-rs vide. Build isolé en cours et CI GitHub HTTP404 à ce stade.

- 2026-11-18T19:31:29Z | build renderer local accepté | pnpm --dir apps/gui-renderer run build --outDir <pack>/dist, même arbre 3b498d3 que 8598866. Sortie réelle exit0, Vite 7.3.8, 1 377 modules transformés, 9m14s, avertissement bundle JS 873 628 octets (500 kB dépassés). Trois fichiers, 880 428 octets. SHA-256 et tailles identiques à dist de référence (JS 6f48fcdf5504626e16f798bedbeb0b6c061452b317c5fb7476298c977926903d, CSS 68607848cafde6515e55999b456a67493d7dc0ae675de48bc8eea1053893e058, HTML 7286b089e977d5216918234d2be06f18d57330c0f652c2a0a1ea9a9830247aa5). Contrôle diff ts-rs vide. Typecheck/lint et 7/7 tests renderer consignés à l’entrée précédente. Ces contrôles locaux ne qualifient pas la CI GitHub ni le diagnostic GUI. Pack isolé reconstructible, résumé accepté avant retrait.

- 2026-11-18T19:59:05Z | fermeture pack renderer accepté | ROOT a retiré les quatre fichiers du pack renderer-dev, 881 436 octets logiques, chemin exact absent. La recette, les digests des trois actifs et les résultats restent dans 9107a99.

- 2026-11-18T20:45:49Z | recontrôle de la publication | Git ls-remote à 20:37Z confirme origin/dev 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0. Même requête GitHub Actions au SHA renvoie HTTP404. La CI reste à qualifier.

- 2026-11-19T18:57:42Z | relecture distante et clôture physique | Git confirme `origin/dev` à 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0 (`git ls-remote --exit-code origin refs/heads/dev` exit0). `gh run list --repo Needdoliprane/unleash --branch dev --commit 85988665786b1b14d1ca5d74a4fbaba9e5cee2b0`, lecture API du dépôt et des checks du commit retournent chacune HTTP 404 dans le contexte disponible. CI distante toujours non vérifiée. m1_integration observe que le résidu t02 est toujours un dossier SMB réel sans .git et absent du registre Git. Ref fe47bc7 ancêtre du SHA publié, aucun détenteur détecté au lsof borné (avertissement Time Machine distinct). La preuve historique est compatible avec ce résidu ; pas de nouvelle comparaison complète du contenu. Aucune suppression, clôture physique ouverte. Aucun changement à dev.

- 2026-11-22T13:58:01Z | relecture distante | Git confirme `origin/dev` à `85988665786b1b14d1ca5d74a4fbaba9e5cee2b0`. `gh run list` sur ce SHA retourne encore HTTP 404. CI non vérifiée.

- 2026-11-22 | inventaire du résidu t02 | ROOT a vérifié que `.claude/worktrees/g0002-m1-t02` est un dossier SMB réel, sans `.git` et absent de `git worktree list --porcelain`. `fe47bc760f84903387ea4acbd6111145a8ac9fff` est ancêtre d’`origin/dev@8598866`. Sur 49 répertoires, 255 fichiers suivis correspondent aux empreintes des blobs de ce commit. Aucun fichier suivi divergent ni fichier spécial observé. Le relevé donne 5 338 112 octets alloués avant retrait.

- 2026-11-22T16:46:23Z | origine des fichiers ignorés | Comparer le parcours sans suivi de lien à `git ls-tree -r --name-only -z fe47bc7`, puis contrôler les chemins avec `git check-ignore --no-index --stdin -z`. Les 207 chemins ignorés appartiennent à `crates/unleash-gui`. Les 203 TOML ont l’en-tête généré et correspondent aux commandes déclarées dans `build.rs`, identique à celui de `8598866`. Chaque TOML contient les permissions allow/deny de sa commande. Les quatre JSON de `gen/schemas` sont lisibles sous les noms attendus. Les entrées de génération sont dans Git. `lsof -nP +D` sur ce chemin renvoie le code 1, sans résultat et avec un avertissement de couverture incomplète. Le résidu physique et la référence sont encore présents. ROOT doit confirmer les derniers consommateurs et la méthode de retrait admise pour le chemin désormais sans métadonnées Git.

### Report du correctif du workflow de validation sur `dev`

Le 22 novembre, `git ls-remote --exit-code origin refs/heads/dev` confirme `85988665786b1b14d1ca5d74a4fbaba9e5cee2b0`. La lecture des exécutions par `gh api` renvoie HTTP 404 avec l’authentification déjà configurée. `dev` n’est ouvert dans aucun worktree. Le workflow de `8598866` correspond exactement au parent du correctif déjà vérifié sur la branche M2. Les manifestes nécessaires à ses quatre jobs sont présents dans M1, et le renderer déclare `pnpm@10.34.9` dans le même blob que sur M2. Voir la [preuve du correctif CI](../g0003-m2/journal.md#preuve-du-correctif-ci).

ROOT compose `b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31`, parent `8598866`, arbre `51c57632fe0bf40cf5498caf1d3d45c3e705eb63`. Le seul chemin modifié est `.github/workflows/ci.yml`. Les octets du workflow sont identiques à `7c41995`, SHA-256 `9a10eb586910d845c37d1ae7c4c9265eaf52415f8148f943d192a7d065016ca1`. Le premier essai hors ligne manque le module Go. La récupération officielle du module aboutit, puis le lancement par `go run …@v1.7.12` expire avec le répertoire de build sur SMB. ROOT relit le module acquis et utilise `go run -mod=readonly ./cmd/actionlint -shellcheck= -pyflakes= -no-color -` depuis la source v1.7.12 du cache générique, Go 1.26.4. En entrée, les deux blobs Git figés. Le workflow publié rend trois diagnostics `hashFiles` et code 1. Le candidat rend code 0 sans diagnostic (session `1575`, reçus `ae6e20` et `336bea`, empreinte du log `da373ff13f46254099df946b1066f2c70f40f09e945a096861b35cc88b1e8ce7`). `git diff --check` passe. Les 369 résultats Rust, les sept résultats renderer et les validations locales de `8598866` sont réutilisables sur leurs entrées de produit identiques. GitHub Actions reste à observer.

Pour valider ce report sur la base M1, ROOT reprend les mandats en lecture seule de `/root/m2_retex_spec` (`01a20362-1ba8-7190-9d2f-bb60ecb49cbc`) et `/root/m2_retex_standards` (`01a20361-e591-7a91-bd0b-9cc6d9ce4158`). Sol 6.1 high, parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, compte de la session. Ils examinent la compatibilité des manifestes M1, l’identité du blob accepté et les preuves applicables de `b7c73bb`. Checkout canonique et pack `.claude/evidence/g0002-m1/ci-reprise/20261122-workflow/`. ROOT conserve l’écriture des registres et libère le pack après les remises et la composition.

Spec et Standards acceptent `b7c73bb` sur la base M1. Les prérequis des jobs sont tous présents dans Git. Les deux axes confirment le maintien des commandes, des quatre jobs, de la matrice et des déclencheurs. Ils relisent les trois diagnostics du témoin puis la sortie verte du candidat, et confirment leur filiation aux octets pertinents. Standards relève que le binaire construit depuis le module v1.7.12 annonce `(devel)`. Les preuves locales de production gardent leur périmètre, et la CI distante reste à observer.

ROOT confie la mise à jour locale de `refs/heads/dev` à l’intégrateur `/root/m2_integrator` (`01a203d2-7a8f-7332-bed3-834ab66e50e4`, parent `01a1ff0e-1688-78b2-8400-dc5d56cae11b`, compte de la session). Mandat sur `8598866` vers `b7c73bb` en avance rapide avec vérification de l’ancienne ref, sans checkout de `dev`. La remise atteste le parent, le périmètre d’un seul fichier, la conservation du checkout M2 et le writer libéré. ROOT est responsable de la publication sur `dev`, du contrôle de la CI à distance et du retrait des artefacts après remise.

L’intégrateur avance `dev` par `update-ref` conditionnel. L’arbre, le parent et le seul blob du workflow concordent. Le checkout `goal/g0003-m2@8be18fd` et son index vide sont préservés à l’octet. ROOT vérifie la ref locale et reprend le writer. À 20:11 UTC, `git push --porcelain origin refs/heads/dev:refs/heads/dev` renvoie code 0 pour `8598866..b7c73bb`. `git ls-remote --exit-code origin refs/heads/dev` constate `b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31` sur le serveur et le tracking local concorde (session `14856`, reçu `8b0b3d`). Le seul changement publié concerne le workflow. La composition Git avec M2 retrouve exactement son arbre `489a8630066e9028dc1c9ca30953b7349724a202` sans conflit (reçu `f8c30c`).

Sur ce SHA, `gh run list --repo Needdoliprane/unleash --branch dev --commit b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31` et `gh api repos/Needdoliprane/unleash/commits/b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31/check-runs` retournent HTTP 404 (reçu `93ab33`, log SHA-256 `95c18c7bfcda6f74f52cd7cd79458e91731bb3cca1b08c344243d0e68fb5cd16`). La page GitHub des checks du même commit indique aussi « Page not found ». La consultation reste ouverte faute d’un résultat de job visible. La prochaine preuve est l’ID et le résultat des jobs pour ce SHA. M1 demeure en cours de clôture.

Après remise des deux relecteurs et de l’intégrateur, la branche `task/g0002-m1/ci-reprise` est retirée via `git branch -d` avec `dev` pour amont. L’absence de la ref est vérifiée. Le retrait initial s’arrête sur `ENOTEMPTY` dans l’exécutable temporaire Go construit lors de la première tentative sur SMB (reçu `a3293d`). Le retrait ciblé suivant enlève 273 fichiers vérifiés, 71 937 888 octets logiques et 72 107 008 alloués (reçu `b4adcf`). Le pack conserve `ci-observation.log` (478 octets) pour la vérification distante et le fichier `.smbdeleteAAAa64c4.4` (5 829 842 octets) dans `go-build1940214808/b001/exe/`. ROOT retire le résidu et ses parents après confirmation de sa libération, puis supprime le reçu après la lecture du résultat de CI. Le snapshot éphémère de la consultation web a été retiré (reçu `8da632`).

La rétro G7 raccroche ce cas à RETEX-005 et RETEX-006. Une compilation d’outil générique dans le pack SMB peut immobiliser son exécutable et gêner le retrait. Le recours au module v1.7.12 dans le cache Go, avec les deux blobs Git fournis sur stdin, a produit les deux résultats de lint. Reprendre cette recette quand actionlint doit être exécuté sur des octets du partage. La comparaison de l’arbre a permis de publier le seul correctif de workflow sur `dev` avec les preuves produit existantes.

La vue courante générée est à jour. Le validateur du checkout est repris avec `uv run --offline --no-project --with jsonschema -- python -B tools/design-package/validate.py .`. Il contrôle 500 empreintes, 402 fichiers, 27 schémas, 35 documents et 3 845 liens, avec zéro erreur et zéro avertissement (session `43629`, reçu `169174`). Le premier appel Python seul avait omis le contrôle des schémas faute de dépendance. Le résultat retenu est celui du contrôle complet.

### Résidu t02 retiré après publication

Le 23 novembre, `git ls-remote --exit-code origin refs/heads/dev` confirme `b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31` (`7a9ed6`). Le commit t02 `fe47bc7` est ancêtre du SHA publié et du checkout actif. Le journal du 18 novembre confirme la fin des consommateurs et le retrait antérieur de l’enregistrement Git. Le contrôle `lsof -nP +D` ciblé ne trouve aucun descripteur du résidu et signale une limite d’énumération sur le montage Time Machine distinct (`44b786`).

ROOT compare de nouveau les 255 fichiers suivis aux blobs de `fe47bc7` et les 207 sorties générées Tauri aux fichiers identiques du checkout principal. Aucune divergence, aucun lien ni fichier spécial. Les 462 fichiers représentent 5 080 848 octets logiques et, avec les 49 dossiers, 6 140 928 octets alloués au relevé (`f6d388`). Après ce contrôle sur le dossier désenregistré, ROOT retire chaque fichier qualifié par son chemin, puis les dossiers vides et la branche locale via `git branch -d task/g0002-m1/t02`. Absences vérifiées sur le partage, dans `git worktree list --porcelain` et dans les refs (`d78a8f`, `c5e00f`). Aucun consommateur n’utilise plus le script ponctuel. L’accès à `gh api --silent user` renvoie HTTP 401 et la lecture du résultat de CI du SHA publié reste ouverte (`8c9c34`).

## 24 novembre 2026 — Disposition du WIP de gel hérité F018

Le contrat R7 impose une décision de portée explicite. Le test `t_f018_007_capsule_restore.rs` intégré sur `dev@b7c73bb` maintient le gel après `ReconcileAction`, refuse un reçu sans décision de portée et lève le gel par décision dédiée. Il vérifie la lecture de la décision et son rejeu sans second effet. La preuve `EV-F018-007` porte sur `aa5bd7f`. Le log Docker du candidat `cfe50a9` confirme le succès ciblé de la restauration par capsule. Le blob de test et le corps de `dispose_frozen_scope` correspondent à `dev`. Le reste de la composition a changé, donc ces passages restent attribués à leurs versions observées.

Le correctif historique de `270738e` conserve une levée automatique et le test non suivi l’attend sans invoquer la disposition. ROOT conserve ces deux contenus à titre de provenance dans `.claude/evidence/g0002-m1/legacy-f018/20261124-preserved/`. La recette du reçu applique le patch à `270738e94521357d5abfdf31c63136ba3ed9a9f4`. La reconstruction de `recovery_ops.rs` et la copie du test ont les SHA-256 des deux sources. Le test historique n’a aucun passage observé. À la suite de ce transfert, le checkout imbriqué et son parent peuvent être retirés quand les consommateurs et statuts exacts sont vérifiés. Le changement reste dans le pack de provenance, hors produit et hors suite.

Les consultations F018 sont rendues. Les deux commits sont ancêtres de `dev@b7c73bb` et de `goal/g0003-m2@a4b5ed0`. Le prévol confirme les deux seules entrées de travail, l’absence de montage ciblé et l’absence de descripteur au relevé. L’avertissement `lsof` porte sur le montage Time Machine séparé. Après comparaison des empreintes, ROOT rétablit le seul fichier suivi et retire la copie du test désormais conservée dans le pack. `git worktree remove` et `git branch -d` retirent `g0002-m1-t01b-freeze-fix` et `task/g0002-m1/t01b-freeze-fix`. Les trois absences physique, registre et ref sont vérifiées.

Git signale ensuite le répertoire d’accueil ignoré du parent. Il est vide. ROOT le retire par `rmdir` et clôt le parent `swarm-m1-worker-3-c6dad37d` et sa branche par les mêmes primitives Git. Les trois absences sont vérifiées. Un seul worktree inscrit subsiste, le checkout canonique M2. Le parent et l’imbriqué occupaient ensemble 18 312 Kio au relevé. L’espace disponible sur Data passe de 82 729 432 à 82 728 016 Kio entre les mesures. Le gain disque isolé ne ressort pas de ce delta partagé. Le pack de provenance reste sous ROOT jusqu’à réconciliation du périmètre de recette F018 en M7.

Le dernier dossier désenregistré M1, `g0002-m1-t01a`, a également été retiré après qualification de ses 453 fichiers. Le détail et les preuves de clôture physique et Git sont dans le [journal M2](../g0003-m2/journal.md#clôture-des-quatre-dossiers-smb-désenregistrés).

## 24 novembre 2026 — Accès à la preuve de CI

Git confirme `origin/dev@b7c73bbc41e95cfcd5ec0102ad1f4be0d6021f31`. GitHub CLI 2.90.0 rapporte un seul compte configuré, actif et en erreur. `gh api user` retourne HTTP 401 et code 1. La lecture du dépôt et `gh run list` pour `dev` et ce SHA retournent HTTP 404 et code 1. Les variables de jeton GitHub CLI ne sont pas définies. Reçus d’observation `8eb59a` et `7c516d`.

`/root/worktree_audit` (Terra 6.1 ultra, Codex1) confirme que les registres examinés ne contiennent ni identifiant d’exécution ni verdict du workflow de ce SHA. Les quatre jobs définis, dont Rust sur macOS et Ubuntu, restent à observer. Le retest de la publication via Git et les preuves de produit antérieures fixent les entrées déjà acquises. Le retour d’expérience CI consiste à distinguer la lecture du dépôt avec Git de l’autorisation de lire Actions. L’identifiant, le SHA et les conclusions des jobs restent la preuve attendue à la reprise.

## 26 novembre 2026 — Recherche du déclenchement Actions

L’API d’activité GitHub atteste le push `52017894650` sur `refs/heads/dev` à 18:51:44 UTC, de `b7c73bb` à `22c3272e2415456bb734c3007866dd43a3149408`. L’API Contents fournit le workflow de ce SHA. Il déclare `on.push.branches` pour `main` et `dev` sans filtre de chemins. L’API Actions répond 404 pour `workflows/ci.yml` et rend zéro exécution de type `push` pour ce SHA.

Le vérificateur indépendant `/root/m1_contributing_review` situe le raccord manquant entre la réception du push et l’enregistrement d’une exécution. GitHub documente que `push` couvre les workflows qui figurent seulement dans une branche de travail. La cause du raccord manquant reste à établir. La prochaine preuve est un diagnostic Actions rattaché au push ou un identifiant d’exécution au SHA exact. [Déclencheur push](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)

Le push documentaire `52018523567` porte `dev` à `a7a041c1fdaf43c10ae3afacde465d397a321e4c` à 18:57:58 UTC. Le workflow et les entrées produit restent identiques au parent `22c3272`. La première réponse Actions sur le nouveau SHA donne zéro exécution de type `push`. Les conclusions des jobs restent ouvertes.

À 19 h 11 UTC, les requêtes GitHub `actions/runs?head_sha=<SHA>` et `commits/<SHA>/check-runs` retournent chacune zéro et le code 0 pour `a7a041c`.

Le diagnostic suivant vérifie les réglages et l’enregistrement sur l’ensemble du dépôt avec les accès administrateur. `GET /actions/permissions` rend `enabled=true` et `allowed_actions=all`. `GET /actions/workflows` rend `total_count=0`. `GET /actions/runs?per_page=1` rend aussi `total_count=0`. L’activité `52018523567` attribue le push à un `User`. Ces lectures écartent une désactivation d’Actions au niveau du dépôt et confirment que le workflow reste absent du registre observé. `/root/m1_contributing_review` retrouve la présentation générique sur la page publique Actions. Le diagnostic de la page authentifiée et le premier terminal CI restent ouverts. [Page publique Actions](https://github.com/Needdoliprane/unleash/actions)

Le navigateur de la session affiche « Page not found » pour `Settings → Actions`. L’API administrateur reste la surface qui a livré le réglage et les compteurs. La documentation de GitHub inclut les workflows qui figurent uniquement sur la branche poussée. La cause de l’absence d’enregistrement reste ouverte. [Événement `push`](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)

`/root/m1_contributing_review` contrôle par l’API Contents le répertoire `.github/workflows` sur `a7a041c1fdaf43c10ae3afacde465d397a321e4c`. `ci.yml` est un fichier de 3 615 octets dont le blob `1dbf70faca950650b31c803428f74e2333412e49` correspond à `git ls-tree`. Le chemin et les octets publiés sont établis. GitHub déclenche `push` pour les workflows présents sur la branche poussée. Le type `User` dans l’activité du push ne renseigne pas le type du credential, qui reste inconnu. La prochaine pièce discriminante est le diagnostic d’enregistrement GitHub pour l’activité `52018523567`. Aucun résultat de job n’est disponible. [Événement `push`](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push) · [Règles de déclenchement de `GITHUB_TOKEN`](https://docs.github.com/en/actions/concepts/security/github_token)

La lecture de `GET /commits/a7a041c…/check-suites` trouve une suite unique, `124129388495` de l’app `claude`. Les deux dates de la suite sont `2026-11-26T18:58:00Z`. Sa tête est `dev@a7a041c`, son état est `queued` et elle n’a aucun `check_run` ni conclusion. La lecture du statut Git historique donne aussi zéro contexte. Ce résultat rattache la suite de l’app au même push. Le run GitHub Actions des gates M1 reste ouvert. [API Checks](https://docs.github.com/en/rest/checks/suites#list-check-suites-for-a-git-reference)

Le 27 novembre, `gh run list --repo Needdoliprane/unleash --commit a7a041c1fdaf43c10ae3afacde465d397a321e4c --limit 8 --json databaseId,status,conclusion,headSha,workflowName` rend `[]` et le code 0. Le diagnostic de l’enregistrement Actions du push `52018523567` reste le prochain élément attendu.

Le 27 novembre à 09:30 UTC, ROOT relit les exécutions de `a7a041c1fdaf43c10ae3afacde465d397a321e4c` par `gh run list --repo Needdoliprane/unleash --commit a7a041c1fdaf43c10ae3afacde465d397a321e4c --limit 8 --json databaseId,status,conclusion,headSha,workflowName`. Code 0, résultat `[]`. Le diagnostic d’enregistrement Actions demeure ouvert.

## 27 novembre — Contre-vérification Actions et Darwin

Louis confie à ROOT la reprise de M2, de la CI M1 et des preuves Darwin.
À 11 h 24 UTC, `/root/m2_standards_c2` (Codex2, Sol 6.2 Max, parent
`/root`, lecture seule) confirme les pointeurs locaux par
`git show-ref --verify refs/heads/dev refs/remotes/origin/dev`. La commande
`gh repo view --json nameWithOwner,defaultBranchRef` rend le dépôt attendu
et `main`. `gh run list --branch dev --limit 8 --json databaseId,headSha,status,conclusion,workflowName,url`
rend `[]`. Les trois commandes sortent à 0. La lecture du workflow sur
`a7a041c` confirme le déclencheur `push` et la matrice Linux/macOS.
ROOT vérifie le même SHA côté serveur avec
`git --no-optional-locks ls-remote --heads origin refs/heads/dev`, code 0.
La cause du défaut d’enregistrement Actions reste inconnue. Aucun runner
Darwin affecté n’est observé. Les preuves natives restent `not_run`.

À 11 h 52 UTC, ROOT lit `gh repo view` avec `viewerCanAdminister`, `viewerPermission`, `isArchived` et `isFork`. Le dépôt est accessible au rôle ADMIN, actif et autonome. Le message exact de `a7a041c` ne contient aucun marqueur de saut CI. La création du run reste le raccord manquant.

ROOT vérifie les capacités de reprise sans nouvelle publication.
`GET /actions/runners` rend zéro runner auto-hébergé visible pour ce dépôt
et `GET /commits/a7a041c…/check-suites` rend une seule suite Claude en
attente. Git confirme `HEAD` distant sur `main@a8a4379`, dont le tree
`.github/workflows` est vide. Le workflow de `dev` ne déclare pas
`workflow_dispatch`. Les deux prérequis de déclenchement manuel sont absents.
Ces observations n’expliquent pas le déclenchement `push` manquant.
La CI attend toujours le diagnostic GitHub ou un run enregistré lié à
`a7a041c`. Darwin attend la matrice hébergée ou un runner dédié affecté.
[Déclenchement manuel](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)

À la clôture du port Store F012, ROOT relit `refs/heads/dev` par
`git ls-remote` et retrouve `a7a041c1fdaf43c10ae3afacde465d397a321e4c`.
`gh run list` pour ce SHA sort à 0 avec `[]`. Le diagnostic
GitHub et la preuve Darwin restent ouverts.

À 12 h 46 UTC, la reprise autonome confirme l'accès ADMIN au dépôt public,
avec `main` pour branche par défaut. Les lectures de l'API Actions donnent
`enabled=true`, `allowed_actions=all`, zéro workflow enregistré et zéro
runner auto-hébergé. Pour `a7a041c`, la liste des runs est vide et l'API Checks
compte zéro check exécuté. Aucune PR ouverte de tête `dev` n'expose de
résultat complémentaire. Le déclenchement manuel requiert un workflow
`workflow_dispatch` présent sur la branche par défaut. Le job hébergé
`macos-latest` fournit ARM64 dès qu'une exécution du workflow est admise.
ROOT conserve comme critères le SHA publié, l'identifiant du run et les
conclusions des jobs. Les résultats Darwin restent `not_run`.
[Déclenchement manuel](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) ·
[Runners hébergés](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

ROOT rapproche le 27 novembre la preuve macOS de M1 du SHA publié.
Le 18 novembre, les 369 tests sur 114 suites ont effectivement réussi
sur `dev@85988665786b1b14d1ca5d74a4fbaba9e5cee2b0` en macOS arm64.
`git diff --name-only 8598866 a7a041c -- Cargo.lock Cargo.toml crates apps rust-toolchain.toml`
ne trouve aucun changement sur les entrées du produit. Le diff intégral
concerne le dossier de conception, le guide de contribution et le
workflow. Le blob de ce workflow `1dbf70faca950650b31c803428f74e2333412e49`
est identique à celui dont le lint a été accepté avec `b7c73bb`.
La preuve native locale vaut pour ces entrées M1 inchangées. Il reste à
observer les jobs Linux et macOS de GitHub Actions au SHA publié, ainsi
que les nouveaux parcours Darwin des candidats M2.
[Rapport M1](../../../../qualification/m1/exit.md#vérification-locale)

En parallèle de la reprise du déclenchement distant, ROOT prépare sur
`a7a041c1fdaf43c10ae3afacde465d397a321e4c` un contrôle Linux ARM64
avec renderer et Clippy du workspace dans le banc existant
`5064d9fcad9a`. La source exacte est transférée depuis Git et les
dépendances déjà disponibles sont utilisées hors ligne. Le pack se
trouve dans `.claude/evidence/g0002-m1/20261127-published-linux-codex2/`.
Ce contrôle peut révéler tôt un écart de compilation Linux. Les
conclusions de la CI hébergée gardent leur preuve propre.

L'installation du renderer et sa construction rendent 0. Avec les
mêmes sources, `env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline --workspace --all-targets --all-features -- -D warnings`
rend 101 sur `clippy::similar_names` dans la fonction Linux de
`crates/unleash-platform/src/process_identity.rs:323`.
Le blob de départ de ce fichier est identique à celui de
`4af33bd^`. La correction correspondante de `4af33bd` est déjà
intégrée à M2 dans `244e4a4`. ROOT reprend ce seul blob dans
`task/g0002-m1/linux-ci`, base `a7a041c`, depuis le checkout
réutilisé `.claude/worktrees/g0003-m2-dependency-advisories`.
ROOT est seul écrivain de ce fichier sous ce mandat. Les autres
fichiers de `4af33bd` n'entrent pas dans le port. Le candidat doit
passer au moins le Clippy auparavant rouge et le formatage dans
le même banc, puis les gates affectées avant intégration.

Sur `380c147dda830fa5faf6ea4c6f23fe5d4310b015`, le formatage
rend 0 et Clippy passe `unleash-platform`. Le même contrôle rend
101 sur trois imports inutilisés dans la bibliothèque
`unleash-process-host` sous Linux. ROOT compare leur unique usage
à `4af33bd` et reprend le même attribut de compilation conditionnelle
sur les imports. `80bbddfc161d89089fc29a68c1074a10e1f70df3` est
le candidat à deux fichiers. Le corps de l'exécuteur macOS et
les tests existants restent identiques. ROOT vérifie les deux
changements dans Docker et confie le rapprochement du diff à
`/root/m2_spec_c2` (Codex2, lecture seule, parent
`01a1eeb2-a996-7291-9f6d-1e99f6534683`).

`/root/m2_spec_c2` confirme le port des deux corrections et
l'équivalence du comportement macOS. Le formatage de `80bbddf`
rend 0. Clippy franchit les deux bibliothèques et s'arrête dans
`process_host_runtime.rs` sur des imports et un type auxiliaire
utilisés par des tests déjà propres à macOS. La correction de
`4af33bd` s'applique aux seules déclarations concernées. ROOT
reprend ce delta dans `81a66ddcf0604278439e5b80873afdbb353cdc77`
et lance les gates Linux sur cet arbre. Les cas de test et
leurs conditions d'exécution restent identiques.

Sur `81a66dd`, formatage et Clippy du workspace passent. La suite Rust
dans Docker Linux ARM64 rend 366 réussites, deux échecs et zéro cas
ignoré sur 114 suites. Les deux écarts F011 concernent la date
d'armement d'un double de test et l'observation Linux d'un enfant
terminé avant récolte. Ils correspondent au périmètre de `568c7b2`
déjà qualifié dans M2. ROOT porte les deux fichiers dans
`d9086d3c917ea0b9c70c467eadf70ab7914a6d4f` et borne le nouveau cas du
rapport à Linux. La logique de production macOS reste identique.
Les changements de fixtures et les gates Linux attendent les essais du
candidat, et la CI hébergée requiert toujours sa propre exécution.

Le prévol de reprise de `5064d9fcad9a` refuse un processus résiduel
du test rouge. Le relevé dans le conteneur identifie le PID 67278,
orphelin rattaché à l'init du banc, et son enfant déjà terminé.
L'exécutable et le répertoire courant correspondent au banc M1
et à l'arbre de `81a66dd`. ROOT traite cette seule ressource de test.
La qualification reprend en parallèle sur `a5ad94d1b963`, banc
libéré par F006, avec renderer et sources exactes du nouveau candidat.

ROOT signale uniquement le processus de fixture après recoupement
de son parent, de son exécutable et du SHA de son répertoire courant.
Il vérifie la disparition du processus et de son enfant. La copie
Docker de `81a66dd` (243 736 Kio) est retirée et son absence constatée.
La campagne rouge reste consignée jusqu'à la décision d'intégration.
La revue du dernier port est confiée à `/root/m2_spec_c2` (Codex2,
lecture seule, parent `01a1eeb2-a996-7291-9f6d-1e99f6534683`).

La revue confirme que le rapport Linux observe le même enfant après
le contrôle d'identité, avec son ancre gardée, et que la récolte conserve
son étape séparée. Les assertions précédentes restent présentes.
La preuve macOS historique conserve son périmètre. Les nouvelles
assertions macOS restent `not_run`. Les terminaux renderer, formatage
et Clippy rendent 0 sur `d9086d3`. Les tests et rustdoc doivent encore
rendre leurs résultats.

Sur `d9086d3`, arbre `6b5d1bf5df8597d3c46050f93d31e5af930b14e7`,
la suite Linux ARM64 rend 368 réussites, zéro échec et zéro ignoré
sur 114 suites. Les deux échecs F011 de `81a66dd` deviennent verts.
Les six terminaux du banc `a5ad94d1b963` rendent 0.

```sh
pnpm --dir apps/gui-renderer install --frozen-lockfile --offline --store-dir /opt/pnpm-store
pnpm --dir apps/gui-renderer run build
cargo +1.94.1 fmt --all -- --check
env CARGO_BUILD_JOBS=2 cargo +1.94.1 clippy --locked --offline --workspace --all-targets --all-features -- -D warnings
env CARGO_BUILD_JOBS=2 cargo +1.94.1 test --locked --offline --workspace --all-features --no-fail-fast
env CARGO_BUILD_JOBS=2 RUSTDOCFLAGS=-Dwarnings cargo +1.94.1 doc --locked --offline --workspace --no-deps
```

Le renderer, le verrou des dépendances, le workflow et le dossier de
conception sont identiques à `a7a041c`. Les preuves précédentes sur
ces entrées sont réutilisées. ROOT vérifie l'arbre exact du merge et
la publication normale de `dev`, puis cherche une exécution GitHub
au nouveau SHA. Les tests dans Docker ne couvrent ni les nouveaux
témoins natifs ni le déclenchement de GitHub Actions.

ROOT fusionne le candidat dans `dev@299c680efa99e3411404440b2122f542c856fa54`.
Le diff avec l'arbre Docker testé est vide. Le push ordinaire réussit
et `git ls-remote --exit-code origin refs/heads/dev` retrouve ce SHA.
GitHub atteste l'activité `52121510105` sur `refs/heads/dev` à
13 h 25 min 06 s UTC. La première lecture du nouveau SHA donne
`gh run list` à 0 avec `[]`. Le registre Actions compte toujours
zéro workflow. Le résultat local Linux est accepté et le diagnostic
de déclenchement reste ouvert.

À 13 h 26 UTC, une seconde lecture du SHA `299c680` donne encore
une liste de runs vide et zéro check dans GitHub. Aucun job Linux
ou macOS hébergé n'a de conclusion observable. ROOT conserve
le diagnostic du push `52121510105` comme condition de reprise
de la CI M1. La qualification des nouveaux témoins Darwin attend
l'exécution hébergée ou un autre runner dédié affecté.

ROOT retire `task/g0002-m1/linux-ci` après confirmation du SHA
publié et rend le checkout à `dependency-advisories@a176e7a`,
propre. La copie Docker finale de 243 736 Kio et les 24 journaux
lus et résumés (130 019 octets logiques) sont retirés. Leur
absence est vérifiée. Les caches partagés restent utilisables.

À 13 h 56 UTC, `gh run list --repo Needdoliprane/unleash --commit 299c680efa99e3411404440b2122f542c856fa54 --limit 8 --json databaseId,status,conclusion,headSha,workflowName,url`
sort à 0 avec `[]`. Le diagnostic du push `52121510105` reste ouvert.
Les assertions Darwin du nouvel arbre restent `not_run`.

À 17 h 44 UTC, `gh run list` au SHA `299c680` rend encore `[]`.
L’API Contents confirme `ci.yml` sur ce SHA. L’API de réglages
confirme `enabled=true` et `allowed_actions=all`. Le dépôt est actif
et `main` reste sa branche par défaut. L’API Actions rend 404 pour ce
workflow, comme la lecture du dossier `.github/workflows` sur `main`.
Ces constats ne qualifient aucun run hébergé ni aucune des assertions
Darwin du SHA publié. Le rapprochement du push et du registre reste ouvert.

Le contrôle ultérieur
`gh run list --branch dev --commit 299c680efa99e3411404440b2122f542c856fa54 --limit 3 --json databaseId,headSha,status,conclusion,workflowName`
réussit et rend `[]`. La CI et le runner Darwin restent sans résultat
sur ce SHA.

### 28 novembre — Résultat Actions du SHA publié

`/root/m2_standards_c2`, Codex2 Sol 6.2 Max,
parent ROOT `01a1eeb2-a996-7291-9f6d-1e99f6534683`,
lit GitHub en parallèle de M3. À 05:14:38 UTC,
`gh run list --repo Needdoliprane/unleash --branch dev --commit 299c680efa99e3411404440b2122f542c856fa54 --limit 6 --json name,status,conclusion,headSha,url`
rend `[]`, code 0. Aucun résultat ni lien de run
pour ce SHA. ROOT conserve la preuve Linux et la
cause ouverte du workflow non enregistré. La CI
hébergée et les nouveaux témoins natifs restent
non vérifiés sur ce SHA.

À 14 h 43 UTC, ROOT relit ce SHA avec la même
commande. Code 0 et liste vide. Les résultats
de CI hébergée et du runner macOS restent à fournir.

À 19 h UTC, ROOT confirme que GitHub sert bien
`dev@299c680efa99e3411404440b2122f542c856fa54`. Actions est
activé et autorise toutes les actions. L’API rend zéro workflow
enregistré et zéro run du SHA. La seule suite est celle de
l’app `claude` en attente. Le workflow existe sur `dev`, et sa
lecture sur `main` renvoie 404. L’API des runners propres au
dépôt renvoie zéro enregistrement.

La documentation GitHub indique que `push` couvre aussi les
workflows présents hors de la branche par défaut. L’absence
sur `main` ne suffit donc pas à établir la cause. La prochaine
preuve attendue est un déclenchement identifié avec ses jobs,
dont le runner macOS du SHA publié.
[Déclencheur push](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)

### 28 novembre — Intervention nécessaire pour la CI de M1

À 22 h 04 UTC, ROOT retrouve `dev@299c680efa99e3411404440b2122f542c856fa54`
sur `origin`. L’API Actions retourne zéro workflow et zéro run de `dev`.
L’API Checks rend zéro check pour ce SHA. Actions est activé. GitHub
exige un workflow avec `workflow_dispatch` sur la branche par défaut
pour déclencher un contrôle manuel. Le scénario vise l’arbre exact de
`dev`, avec les mêmes gates Linux et macOS. ROOT demande à Louis
l’autorisation d’un commit limité au workflow sur `main`, puis reprend
à réception. Les autres jalons poursuivent leur qualification.
[Déclenchement manuel](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)

## 29 novembre — CI de `dev` verte, jalon clos

ROOT (session ZCode) reprend la gouvernance du programme. Les huit poussées précédentes de `dev` n'avaient jamais créé d'exécution Actions. Trois sondes sur une branche temporaire `ci-probe`, poussées avec l'identifiant de cette session, se sont exécutés immédiatement : workflow minimal (`46268342114`, jobs `ubuntu-latest` et `macos-latest` en succès), workflow `ci` identique à celui de `dev` (`46268462102`), commit sans changement de workflow (`46268562119` : Rust Linux et macOS en succès, seul `cargo-deny` en échec faute des correctifs d'avis de sécurité, restés sur la lignée M2). Conclusion : la cause tenait aux poussées de la session précédente, non au dépôt ni au workflow ; l'autorisation d'un commit sur `main` demandée le 28 novembre n'a plus d'objet.

Correctif des dépendances porté sur `dev` : worktree `g0002-m1-deny-advisories`, branche `task/g0002-m1/deny-advisories@34474e3a` = `dev@299c680e` plus les trois commits revus le 25 novembre repris par `cherry-pick -x` (`8111acca` `url` 2.5.9 ; `ddb7d485` `cookie` 0.18.3 ; `34474e3a` ignore borné et daté de `cookie` 0.16.2, `deny.toml` identique au commit revu). Gates Linux dans le banc `unleash-bench-root-20261129` (`/tmp` en mémoire ; journaux `evidence/g0000-v1/bench/20261124/logs/rootdeny-*.log`, en-tête `commit=34474e3a…`, un marqueur terminal, code 0 chacun) : renderer, `fmt`, Clippy du workspace, 368 tests réussis, 0 échec, 0 ignoré sur 114 suites, rustdoc ; `cargo deny check` code 0 (`deny-rootdeny2.log`). `dev` avancé et poussé à 14:00:53 UTC.

CI de `dev` : exécution `46270479352` sur `dev@34474e3a1e1217cc557dbccef998879c1dfa016d`, succès, cinq jobs en succès : `Dépendances (cargo-deny)` (`141370044803`), `Dossier de conception` (`141370044981`), `GUI Renderer (React/TypeScript)` (`141370045013`), `Rust (macos-latest)` (`141370045068`) et `Rust (ubuntu-latest)` (`141370045424`). Preuves brutes : `evidence/g0000-v1/ci-20261129/run-46270479352*.json`. Limites : runners hébergés de GitHub (`ubuntu-latest`, `macos-latest` ARM64) ; le poste de Louis n'a pas servi à cette exécution.

**M1 est clos.** Les validations propres à Darwin de ce SHA sont acquises par le runner macOS hébergé.

La vue des travaux est régénérée et vérifiée par `current_state.py --check` avec le générateur de la lignée M2 (`.claude/state` au complet est consigné dans le même commit ; le générateur `tools/design-package/current_state.py` est absent de `dev` jusqu'à l'intégration de M2).

## 29 novembre 2026 — Réconciliation du 29 novembre

M1 est porté par les deux lignées depuis leur base commune `a4b5ed0c` ; la fusion de M3 dans la lignée intégrée (branche `task/g0000-v1/reconcile-m3`, `d7bf88ee`) ne touche ni au jalon clos ni à ses preuves. Détail : `.claude/evidence/g0000-v1/reconcile-m3/REMISE.md`.
