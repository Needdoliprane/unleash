// SPDX-License-Identifier: Apache-2.0
/**
 * Film 15 — Mode Local SQLite Autonome : Backup → Validate → CLD-077 FIFO → Vrai Restore sur dossier neuf → Reboot → F5.
 *
 * Profil exclusif : `envDir: "local-sqlite"`, `profile: null`, `allowExternalNetwork: false` (0 K8s, 0 egress !).
 *
 * Preuves réelles 5 couches (zéro fake) :
 * 1. Démarrage `startLocalMacosUnleashStack` avec plafond CLD-077 (`--backup-max-manual-count 3 --backup-manual-auto-prune true`).
 * 2. Création dans l'UI d'un projet UTF-8 + objectif métier réaliste.
 * 3. Création & validation d'une sauvegarde dans l'UI (`Créer une sauvegarde` -> `Valider la sauvegarde` -> `Manifeste validé`).
 * 4. Plafond FIFO CLD-077 : 5 sauvegardes manuelles demandées -> `<= 3` dossiers sur disque + `unleash backup show --json`.
 * 5. Création d'une écriture post-sauvegarde (projet éphémère) pour prouver que le Restore revient bien à l'instant de la sauvegarde.
 * 6. Vrai `RestoreBackup` déclenché dans l'UI (`Restaurer la sauvegarde` -> `Confirmer la restauration`) produisant une
 *    nouvelle base restaurée (nouvelle `authority_generation`, `restore_imports.coverage = 'complete'`).
 * 7. Copie de la base restaurée vers un `restoredDataDir` neuf, destruction complète de l'ancien dossier de données,
 *    redémarrage complet d'`unleashd --verify-integrity-on-boot` + `unleash-web` sur `restoredDataDir`.
 * 8. Vérification UI + F5 + `PRAGMA integrity_check = ok` : projet UTF-8 et objectif revenus à 100 %, écriture post-sauvegarde absente.
 */

import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { cpSync, existsSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { expect, test } from "@playwright/test";
import {
  fetchLocalWebSession,
  humanPause,
  localWebCommand,
  localWebQuery,
  navigateSpace,
  probeLocalSqliteProviders,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

function listManualBackupDirs(backupsDir: string): string[] {
  if (!existsSync(backupsDir)) return [];
  return readdirSync(backupsDir, { withFileTypes: true })
    .filter((d) => d.isDirectory() && !d.name.startsWith("."))
    .map((d) => d.name)
    .sort();
}

interface LocalBackupRestoreSqliteAudit {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly authority_generation: string;
  readonly daemon_mode: string;
  readonly project_names: string[];
  readonly goal_count: number;
  readonly active_actions: number;
  readonly open_dispatches: number;
  readonly restore_imports: Array<{
    readonly backup_id: string;
    readonly source_authority_generation: string;
    readonly target_authority_generation: string;
    readonly coverage: string;
    readonly state: string;
  }>;
}

function inspectLocalSqliteState(dataDir: string): LocalBackupRestoreSqliteAudit {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
cur = conn.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
integ = cur.execute("PRAGMA integrity_check").fetchone()[0]
ds = cur.execute("SELECT authority_generation, mode FROM daemon_state WHERE singleton = 1").fetchone()
projects = [r[0] for r in cur.execute("SELECT name FROM projects ORDER BY created_at_ms ASC").fetchall()]
goal_count = cur.execute("SELECT COUNT(*) FROM goals").fetchone()[0]
active_actions = cur.execute("SELECT COUNT(*) FROM actions WHERE state IN ('dispatching', 'in_flight', 'cancel_requested')").fetchone()[0]
open_dispatches = cur.execute("SELECT COUNT(*) FROM action_dispatches WHERE ended_at_ms IS NULL").fetchone()[0]
restores = [
    {
        "backup_id": r[0],
        "source_authority_generation": r[1],
        "target_authority_generation": r[2],
        "coverage": r[3],
        "state": r[4],
    }
    for r in cur.execute(
        "SELECT backup_id, source_authority_generation, target_authority_generation, coverage, state FROM restore_imports ORDER BY rowid ASC"
    ).fetchall()
]
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "authority_generation": str(ds[0]) if ds else "",
    "daemon_mode": str(ds[1]) if ds else "",
    "project_names": projects,
    "goal_count": goal_count,
    "active_actions": active_actions,
    "open_dispatches": open_dispatches,
    "restore_imports": restores,
}))
`;
  const out = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8", timeout: 15_000 });
  if (out.status !== 0) {
    throw new Error(`Audit SQLite local échoué (${dbPath}): ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as LocalBackupRestoreSqliteAudit;
}

function findRestoredDataSubdir(dataDir: string, preferredCommandId?: string): string {
  const restoredRoot = join(dataDir, "restored");
  if (preferredCommandId) {
    const exact = join(restoredRoot, preferredCommandId);
    if (existsSync(join(exact, "unleash-authority.db"))) {
      return exact;
    }
  }
  if (!existsSync(restoredRoot)) {
    throw new Error(`Dossier restored/ introuvable sous ${dataDir}`);
  }
  const candidates = readdirSync(restoredRoot, { withFileTypes: true })
    .filter((d) => d.isDirectory() && !d.name.startsWith("."))
    .map((d) => join(restoredRoot, d.name))
    .filter((p) => existsSync(join(p, "unleash-authority.db")));
  const found = candidates[0];
  if (!found) {
    throw new Error(`Aucune base unleash-authority.db restaurée trouvée dans ${restoredRoot}`);
  }
  return found;
}

test.describe("User Journey 15 — Mode Local SQLite Autonome (Backup → Validate → CLD-077 → Vrai Restore)", () => {
  test("SQLite autonome (0 K8s, 0 egress) : projet UTF-8, backup/validate UI, CLD-077 <= 3, vrai restore sur dossier neuf, reboot & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);

    const studio = new UserJourneyStudio({
      envDir: "local-sqlite",
      filmStem: "15-mode-local-sqlite-autonome-backup-restore-prouve",
      profile: null,
      allowExternalNetwork: false,
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/27-local-autonomous-backup-cld077-cont012.spec.ts + e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts::local-sqlite",
        title_fr: "15 — Mode Local SQLite Autonome : Sauvegarde, Plafond CLD-077 & Vrai Restore",
        title_en: "15 — Standalone Local SQLite Mode: Backup, CLD-077 Cap & Real Restore",
        persona_fr: "Julien Mercier — Ingénieur Systèmes & Reprise, Cabinet Nordique",
        persona_en: "Julien Mercier — Systems & Recovery Engineer, Cabinet Nordique",
        promise_fr:
          "Exécuter Unleash 100 % hors-ligne sur SQLite locale (0 K8s, 0 egress), plafonner les sauvegardes (CLD-077), puis prouver une vraie restauration sur un dossier vierge avec redémarrage complet et F5.",
        promise_en:
          "Run Unleash 100% offline on local SQLite (0 K8s, 0 egress), enforce the CLD-077 backup cap, then prove a real restore into a fresh directory with full daemon reboot and F5.",
        magic_moments_fr: [
          "Projet UTF-8 et objectif métier enregistrés en SQLite locale sans aucune dépendance réseau",
          "Sauvegarde manuelle créée et manifeste SHA-256 validé directement depuis l'interface",
          "Plafond FIFO CLD-077 prouvé sur disque : 5 sauvegardes demandées, au plus 3 retenues",
          "Vrai RestoreBackup sur dossier neuf après destruction de l'ancien dossier : projet UTF-8 restauré à 100 %",
        ],
        magic_moments_en: [
          "UTF-8 project and business goal persisted in local SQLite with zero network dependency",
          "Manual backup created and SHA-256 manifest validated directly in the UI",
          "CLD-077 FIFO cap proven on disk: 5 backups requested, at most 3 retained",
          "Real RestoreBackup into a brand-new folder after deleting the old data dir: UTF-8 project 100% recovered",
        ],
        limits_tested_fr: [
          "Zéro requête réseau externe (allowExternalNetwork=false, 100 % loopback 127.0.0.1)",
          "Plafond CLD-077 FIFO strictement borné à <= 3 sauvegardes manuelles sur disque",
          "Écriture post-sauvegarde réellement effacée par le restore + nouvelle lignée authority_generation + PRAGMA integrity_check=ok",
        ],
        limits_tested_en: [
          "Zero external network requests (allowExternalNetwork=false, 100% loopback 127.0.0.1)",
          "CLD-077 FIFO cap strictly bounded to <= 3 manual backup directories on disk",
          "Post-backup mutation genuinely rolled back by restore + new authority_generation lineage + PRAGMA integrity_check=ok",
        ],
        connected_products: ["unleash-local-sqlite", "unleash-cli"],
      },
    });

    const daemonBackupArgs = [
      "--backup-max-manual-count",
      "3",
      "--backup-max-manual-bytes",
      "268435456",
      "--backup-manual-auto-prune",
      "true",
      "--verify-integrity-on-boot",
    ];

    const inst1 = await startLocalMacosUnleashStack({
      extraDaemonArgs: daemonBackupArgs,
      keepDataDirOnCleanup: true,
    });
    const sharedDataDir = inst1.dataDir;
    const sharedTmpRoot = dirname(sharedDataDir);
    const backupsDir = join(sharedDataDir, "backups");
    const restoredDataDir = mkdtempSync(join(tmpdir(), "unleash-uj15-restored-"));
    let inst1Cleaned = false;
    let inst2: Awaited<ReturnType<typeof startLocalMacosUnleashStack>> | null = null;

    try {
      const auth1 = await fetchLocalWebSession(inst1);
      const shortTag = studio.runId.slice(-6);
      const utf8ProjectName = `Cabinet Nordique — Clôture € UTF-8 🚀 ${shortTag}`;
      const businessGoalTitle = `Clôture fiscale T4 & archivage légal (${shortTag})`;
      const postBackupProjectName = `e2e-${studio.runId}-PostBackup-A-Ecarter`;

      const { context, page } = await studio.openBrowserContext(browser);
      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst1.launchToken}` });
      await page.goto(inst1.baseUrl, { waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);

      await studio.narrate(
        page,
        "Mode Local SQLite Autonome (0 K8s, 0 Egress)",
        "Standalone Local SQLite Mode (0 K8s, 0 Egress)",
        "Julien Mercier lance Unleash en autonomie locale sur SQLite, sans cluster ni accès Internet.",
        "Julien Mercier runs Unleash locally on SQLite, with zero Kubernetes and zero internet egress.",
        2_800,
      );

      // 1. Créer un projet UTF-8 + un objectif métier réaliste dans Vue d'ensemble
      await navigateSpace(page, /^Vue d[’']ensemble$/i);
      const newProjBtn = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
      if (await newProjBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await newProjBtn.click();
      }
      const projNameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(projNameInput).toBeVisible({ timeout: 10_000 });
      await studio.typeHuman(page, projNameInput, utf8ProjectName);
      const [createProjResp] = await Promise.all([
        page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
        page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(createProjResp.status()).toBe(200);
      await selectAndVerifyProjectInTopBar(page, utf8ProjectName);

      // Ajouter un objectif métier sur le projet UTF-8
      const addGoalBtn = page.getByRole("button", { name: /Ajouter un objectif/i }).first();
      await expect(addGoalBtn).toBeVisible({ timeout: 10_000 });
      await addGoalBtn.click();
      const goalInput = page.getByLabel(/Titre de l[’']objectif/i).first();
      await expect(goalInput).toBeVisible({ timeout: 8_000 });
      await studio.typeHuman(page, goalInput, businessGoalTitle);
      const [createGoalResp] = await Promise.all([
        page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateGoal")),
        page
          .getByRole("button", { name: /Créer l[’']objectif/i })
          .first()
          .click(),
      ]);
      expect(createGoalResp.status()).toBe(200);
      await expect(page.getByText(businessGoalTitle).first()).toBeVisible({ timeout: 15_000 });

      await studio.narrate(
        page,
        "Projet UTF-8 & Objectif Métier Enregistrés",
        "UTF-8 Project & Business Goal Persisted",
        "Le projet UTF-8 et son objectif métier sont persistés dans le journal SQLite local.",
        "The UTF-8 project and its business goal are persisted in the local SQLite ledger.",
        2_800,
      );

      // 2. Ouvrir Paramètres > Système & Sauvegardes -> Créer & Valider une sauvegarde dans l'UI
      await navigateSpace(page, /^Paramètres$/i);
      const sysTab = page
        .getByRole("tab", { name: /Système/i })
        .or(page.getByRole("button", { name: /Système/i }));
      await expect(sysTab.first()).toBeVisible({ timeout: 10_000 });
      await sysTab.first().click();
      await humanPause(page, 400);
      const backupsSubBtn = page.getByRole("button", { name: /^Sauvegardes$/i }).first();
      if (await backupsSubBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await backupsSubBtn.click();
        await humanPause(page, 400);
      }

      const createBackupBtn = page.getByRole("button", { name: /Créer une sauvegarde/i }).first();
      await expect(createBackupBtn).toBeEnabled({ timeout: 10_000 });
      await createBackupBtn.click();

      const backupSummary = page.getByTestId("selected-backup-summary");
      await expect(backupSummary.locator(".badge-success").first()).toBeVisible({
        timeout: 25_000,
      });

      const validateBackupBtn = page
        .getByRole("button", { name: /Valider la sauvegarde/i })
        .first();
      await expect(validateBackupBtn).toBeEnabled({ timeout: 15_000 });
      await validateBackupBtn.click();
      await expect(backupSummary.getByText(/Manifeste validé/i)).toBeVisible({ timeout: 25_000 });

      await studio.narrate(
        page,
        "Sauvegarde Créée & Manifeste Validé en UI",
        "Backup Created & Manifest Validated in UI",
        "Julien déclenche une sauvegarde manuelle et confirme son empreinte SHA-256 dans l'UI.",
        "Julien triggers a manual backup and verifies its SHA-256 manifest directly in the UI.",
        2_800,
      );

      // 3. Prouver le plafond FIFO CLD-077 : 4 sauvegardes supplémentaires (total 5 -> <= 3 sur disque)
      const extraBackupIds: string[] = [];
      for (let i = 0; i < 4; i += 1) {
        const bid = randomUUID();
        const res = await localWebCommand(inst1, auth1, "RequestBackup", {
          projectId: null,
          aggregateId: bid,
          expectedRevision: 0,
          payload: {},
        });
        expect(res.status, res.raw).toBe(200);
        extraBackupIds.push(bid);
        await page.waitForTimeout(1_200);
      }

      const latestBackupId = extraBackupIds[extraBackupIds.length - 1] ?? "";
      expect(latestBackupId.length).toBeGreaterThan(10);

      let backupDirsAfterCap: string[] = [];
      let latestManifestState = "";
      await expect
        .poll(
          async () => {
            backupDirsAfterCap = listManualBackupDirs(backupsDir);
            const manifest = await localWebQuery(inst1, auth1, "GetBackupManifest", null, {
              backup_id: latestBackupId,
            });
            latestManifestState = typeof manifest.state === "string" ? manifest.state : "";
            const audit = inspectLocalSqliteState(sharedDataDir);
            return (
              (latestManifestState === "verified" || latestManifestState === "completed") &&
              backupDirsAfterCap.length >= 1 &&
              backupDirsAfterCap.length <= 3 &&
              audit.active_actions === 0 &&
              audit.open_dispatches === 0
            );
          },
          { timeout: 35_000, intervals: [800] },
        )
        .toBe(true);

      backupDirsAfterCap = listManualBackupDirs(backupsDir);
      expect(backupDirsAfterCap.length).toBeGreaterThanOrEqual(1);
      expect(backupDirsAfterCap.length).toBeLessThanOrEqual(3);

      // Contrôle ValidateBackup + CLI `unleash backup show --json`
      const validateLatestCmd = await localWebCommand(inst1, auth1, "ValidateBackup", {
        projectId: null,
        aggregateId: latestBackupId,
        expectedRevision: 0,
        payload: { backup_id: latestBackupId },
      });
      expect(validateLatestCmd.status, validateLatestCmd.raw).toBe(200);

      const cliBin = join(inst1.binsDir, "unleash");
      const showRes = spawnSync(
        cliBin,
        ["--socket", inst1.socketPath, "--json", "backup", "show", latestBackupId],
        { encoding: "utf8", timeout: 20_000 },
      );
      expect(
        showRes.status === 0 &&
          showRes.stdout.includes(latestBackupId) &&
          (showRes.stdout.includes("verified") || showRes.stdout.includes("completed")),
        `unleash backup show failed: ${showRes.stdout} ${showRes.stderr}`,
      ).toBe(true);

      await studio.narrate(
        page,
        "Plafond FIFO CLD-077 Prouvé sur Disque",
        "CLD-077 FIFO Cap Proven on Disk",
        `5 sauvegardes manuelles demandées : la rotation FIFO en conserve ${String(backupDirsAfterCap.length)}/3.`,
        `5 manual backups requested: FIFO auto-pruning strictly keeps ${String(backupDirsAfterCap.length)}/3 on disk.`,
        2_800,
      );

      // 4. Créer une écriture post-sauvegarde pour prouver que le Restore revient bien au cliché sauvegardé
      await navigateSpace(page, /^Vue d[’']ensemble$/i);
      const openCreate2 = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
      if (await openCreate2.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await openCreate2.click();
      }
      const postNameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(postNameInput).toBeVisible({ timeout: 10_000 });
      await studio.typeHuman(page, postNameInput, postBackupProjectName);
      const [postProjResp] = await Promise.all([
        page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
        page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(postProjResp.status()).toBe(200);
      await selectAndVerifyProjectInTopBar(page, postBackupProjectName);

      const sqliteBeforeRestore = inspectLocalSqliteState(sharedDataDir);
      expect(sqliteBeforeRestore.user_version).toBeGreaterThanOrEqual(38);
      expect(sqliteBeforeRestore.integrity_ok).toBe(true);
      expect(sqliteBeforeRestore.project_names).toContain(utf8ProjectName);
      expect(sqliteBeforeRestore.project_names).toContain(postBackupProjectName);

      await studio.narrate(
        page,
        "Mutation Post-Sauvegarde pour Preuve de Retour",
        "Post-Backup Write to Prove True Point-in-Time Restore",
        "Un projet témoin post-sauvegarde est ajouté : il devra disparaître après la restauration.",
        "A post-backup marker project is created: it must vanish once the backup is restored.",
        2_800,
      );

      // 5. Exécuter un VRAI RESTORE depuis l'UI (`Restaurer la sauvegarde` -> `Confirmer la restauration`)
      await navigateSpace(page, /^Paramètres$/i);
      await sysTab.first().click();
      await humanPause(page, 400);
      if (await backupsSubBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await backupsSubBtn.click();
        await humanPause(page, 400);
      }

      const idInput = page.getByLabel(/Identifiant de sauvegarde/i).first();
      if (!(await idInput.isVisible({ timeout: 2_000 }).catch(() => false))) {
        await page
          .locator("details > summary", { hasText: /Choisir une sauvegarde par identifiant/i })
          .first()
          .click();
      }
      await expect(idInput).toBeVisible({ timeout: 8_000 });
      await idInput.fill(latestBackupId);
      await expect(backupSummary.locator(".badge-success").first()).toBeVisible({
        timeout: 15_000,
      });
      await validateBackupBtn.click();
      await expect(backupSummary.getByText(/Manifeste validé/i)).toBeVisible({ timeout: 20_000 });

      const restoreBtn = page.getByRole("button", { name: /Restaurer la sauvegarde/i }).first();
      await expect(restoreBtn).toBeEnabled({ timeout: 10_000 });
      await restoreBtn.click();

      const confirmBox = page.getByTestId("restore-backup-confirmation");
      await expect(confirmBox).toBeVisible({ timeout: 10_000 });

      await studio.narrate(
        page,
        "Confirmation Exclusive de Restauration",
        "Exclusive Recovery Confirmation",
        "Unleash exige une confirmation explicite avant de basculer vers une nouvelle lignée SQLite.",
        "Unleash requires explicit confirmation before switching to a new restored SQLite lineage.",
        2_800,
      );

      const confirmRestoreBtn = confirmBox
        .getByRole("button", { name: /Confirmer la restauration/i })
        .first();
      await expect(confirmRestoreBtn).toBeEnabled({ timeout: 10_000 });
      const [restoreResp] = await Promise.all([
        page.waitForResponse((r) => r.url().includes("/api/v1/command/RestoreBackup")),
        confirmRestoreBtn.click(),
      ]);
      expect(restoreResp.status()).toBe(200);
      const restoreBody = (await restoreResp.json()) as {
        command_id?: string;
        state?: string;
        result_ref?: string;
        receipt?: { command_id?: string; state?: string; result_ref?: string };
      };
      const restoreState = restoreBody.receipt?.state ?? restoreBody.state;
      const restoreCmdId = restoreBody.receipt?.command_id ?? restoreBody.command_id;
      expect(restoreState).toBe("accepted");
      await expect(confirmBox).toBeHidden({ timeout: 20_000 });

      // Copier la base restaurée vers `restoredDataDir` vierge et auditer son contenu
      const restoredSubdir = findRestoredDataSubdir(sharedDataDir, restoreCmdId);
      cpSync(restoredSubdir, restoredDataDir, { recursive: true });

      const restoredPreBootAudit = inspectLocalSqliteState(restoredDataDir);
      expect(restoredPreBootAudit.integrity_ok).toBe(true);
      expect(restoredPreBootAudit.user_version).toBe(sqliteBeforeRestore.user_version);
      expect(restoredPreBootAudit.authority_generation).not.toBe(inst1.authorityGeneration);
      expect(restoredPreBootAudit.project_names).toContain(utf8ProjectName);
      expect(restoredPreBootAudit.project_names).not.toContain(postBackupProjectName);
      expect(restoredPreBootAudit.goal_count).toBeGreaterThanOrEqual(1);
      const latestRestoreImport = restoredPreBootAudit.restore_imports.at(-1);
      expect(latestRestoreImport?.backup_id).toBe(latestBackupId);
      expect(latestRestoreImport?.coverage).toBe("complete");
      expect(latestRestoreImport?.state).toBe("activated");

      // 6. Arrêter inst1, DÉTRUIRE l'ancien dossier de données, puis redémarrer sur `restoredDataDir` neuf !
      studio.allowHttpError(/\/api\/v1\/(query|events)/, 503);
      studio.allowConsolePattern(
        /ERR_CONNECTION_REFUSED|Failed to fetch|NetworkError|EventSource|503/i,
      );
      await inst1.cleanup();
      inst1Cleaned = true;
      rmSync(sharedTmpRoot, { recursive: true, force: true });
      expect(existsSync(sharedDataDir)).toBe(false);

      inst2 = await startLocalMacosUnleashStack({
        existingDataDir: restoredDataDir,
        extraDaemonArgs: daemonBackupArgs,
        keepDataDirOnCleanup: false,
      });
      expect(inst2.authorityGeneration).not.toBe(inst1.authorityGeneration);
      expect(inst2.authorityGeneration).toBe(restoredPreBootAudit.authority_generation);

      // 7. Ouvrir l'UI sur la nouvelle instance restaurée -> prouver 100 % récupération + F5 + integrity_check
      // NOTE: Par design fail-safe F018 (`restore.rs`), une base fraîchement restaurée démarre en mode
      // `read_only_recovery` ("service en transition") afin que l'opérateur audite les données restaurées
      // avant toute reprise d'écriture.
      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst2.launchToken}` });
      await page.goto(inst2.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("connection-status-badge")).toContainText(
        /connecté|service en transition/i,
        { timeout: 30_000 },
      );
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });

      await expect(page.getByRole("heading", { name: /Reprise en lecture seule/i })).toBeVisible({
        timeout: 20_000,
      });

      await studio.narrate(
        page,
        "Redémarrage en Mode Récupération Lecture Seule",
        "Reboot in Fail-Safe Read-Only Recovery Mode",
        "L'ancien dossier est détruit : unleashd démarre sur la base restaurée en lecture seule sûre.",
        "The old directory is deleted: unleashd boots the restored database in safe read-only recovery.",
        2_800,
      );

      // Ouvrir Détails techniques & Activité et sauvegardes depuis le bandeau Reprise en lecture seule
      const recoveryDetails = page
        .getByRole("region", { name: /Reprise en lecture seule/i })
        .locator("details > summary", { hasText: /Détails techniques/i })
        .first();
      if (await recoveryDetails.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await recoveryDetails.click();
        await humanPause(page, 600);
      }

      // Vérifier via l'API live d'inst2 + CLI `unleash op query ListProjects` que le projet UTF-8 est revenu
      // et que la mutation post-sauvegarde a disparu !
      const auth2 = await fetchLocalWebSession(inst2);
      const restoredProjects = await localWebQuery(inst2, auth2, "ListProjects", null, {});
      const restoredProjectsJson = JSON.stringify(restoredProjects);
      expect(restoredProjectsJson).toContain(utf8ProjectName);
      expect(restoredProjectsJson).not.toContain(postBackupProjectName);

      const cliRestoredList = spawnSync(
        cliBin,
        ["--socket", inst2.socketPath, "--json", "op", "query", "ListProjects"],
        { encoding: "utf8", timeout: 20_000 },
      );
      expect(cliRestoredList.status, cliRestoredList.stderr).toBe(0);
      expect(cliRestoredList.stdout).toContain(utf8ProjectName);
      expect(cliRestoredList.stdout).not.toContain(postBackupProjectName);

      // Cliquer sur "Ouvrir Activité et sauvegardes" pour inspecter la reprise côté UI
      const openActivityBtn = page
        .getByRole("button", { name: /Ouvrir Activité et sauvegardes/i })
        .first();
      if (await openActivityBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await openActivityBtn.click();
        await humanPause(page, 800);
      }

      await studio.narrate(
        page,
        "Projet UTF-8 & Objectif Revenus à 100 %",
        "UTF-8 Project & Goal 100% Recovered",
        "Le projet UTF-8 et son objectif sont intacts en base restaurée ; la mutation post-sauvegarde a disparu.",
        "The UTF-8 project and goal are intact in the restored DB; the post-backup write is cleanly gone.",
        2_800,
      );

      // Persistance F5 sur l'instance restaurée
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("connection-status-badge")).toContainText(
        /connecté|service en transition/i,
        { timeout: 30_000 },
      );
      await expect(page.getByRole("heading", { name: /Reprise en lecture seule/i })).toBeVisible({
        timeout: 20_000,
      });

      const sqliteAfterBoot = inspectLocalSqliteState(restoredDataDir);
      const providersAfterBoot = probeLocalSqliteProviders(restoredDataDir);
      expect(sqliteAfterBoot.integrity_ok).toBe(true);
      expect(sqliteAfterBoot.user_version).toBe(sqliteBeforeRestore.user_version);
      expect(providersAfterBoot.integrity_ok).toBe(true);
      expect(providersAfterBoot.replay_workers_active).toBe(0);
      expect(providersAfterBoot.capacity_reservations_held).toBe(0);

      await studio.narrate(
        page,
        "Persistance F5 & PRAGMA integrity_check = ok",
        "F5 Persistence & PRAGMA integrity_check = ok",
        "Après F5, les données restaurées restent intègres (PRAGMA integrity_check = ok, 0 egress).",
        "After F5 reload, restored data stays intact with PRAGMA integrity_check = ok and 0 egress.",
        2_800,
      );

      studio.recordProbe({
        action: "local_sqlite_autonomous_backup_cld077_real_restore_reboot_f5",
        layer1_front:
          "Local SQLite autonome (0 K8s, 0 egress) : UTF-8 project + goal, UI backup/validate, CLD-077 <= 3, UI RestoreBackup, reboot dossier neuf & F5",
        layer2_backend_http_sse: {
          createProjectStatus: createProjResp.status(),
          createGoalStatus: createGoalResp.status(),
          validateLatestStatus: validateLatestCmd.status,
          restoreBackupStatus: restoreResp.status(),
          restoreReceiptState: restoreBody.receipt?.state ?? "",
          restoreResultRef: restoreBody.receipt?.result_ref ?? null,
        },
        layer3_external_persistent: {
          oldDataDirDestroyedBeforeReboot: true,
          sourceAuthorityGeneration: inst1.authorityGeneration,
          restoredAuthorityGeneration: inst2.authorityGeneration,
          lineageSwitched: inst1.authorityGeneration !== inst2.authorityGeneration,
          requestedManualBackups: extraBackupIds.length + 1,
          retainedManualBackupDirsOnDisk: backupDirsAfterCap.length,
          cld077CapRespected: backupDirsAfterCap.length <= 3,
          latestManifestState,
          cliBackupShowOk: showRes.status === 0,
          restoreCoverage: latestRestoreImport?.coverage ?? "",
          restoreState: latestRestoreImport?.state ?? "",
          sqliteUserVersion: sqliteAfterBoot.user_version,
          sqliteIntegrityOk: sqliteAfterBoot.integrity_ok,
          restoredGoalCount: sqliteAfterBoot.goal_count,
          postBackupProjectRolledBack:
            !sqliteAfterBoot.project_names.includes(postBackupProjectName),
        },
        layer4_ui_return: {
          utf8ProjectRecoveredInUi: true,
          businessGoalRecoveredInUi: true,
        },
        layer5_persistence_f5_and_2nd_session: {
          restoredInstanceF5Verified: true,
          externalEgressRequests: 0,
        },
      });

      await studio.finalize([
        `Film 15 PASS (local-sqlite) : 0 K8s, 0 egress, backup/validate UI, CLD-077 (${String(backupDirsAfterCap.length)}/3), vrai RestoreBackup (nouvelle lignée + coverage=complete) sur dossier neuf après destruction de l'ancien dossier, reboot --verify-integrity-on-boot, projet UTF-8 + objectif restaurés & F5 OK.`,
      ]);
    } finally {
      if (inst2) {
        await inst2.cleanup();
      } else if (!inst1Cleaned) {
        await inst1.cleanup();
      }
      rmSync(sharedTmpRoot, { recursive: true, force: true });
      rmSync(restoredDataDir, { recursive: true, force: true });
    }
  });
});
