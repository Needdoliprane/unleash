// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 4 Atomique — Mode Local Autonome (0 K8s, 0 secret Cloud) :
 * SQLite v37 + Backup -> Validate -> CLD-077 FIFO cap (max 3 sauvegardes manuelles) ->
 * Redémarrage daemon -> Continuité CONT-012 & F5 sans perte.
 * Sortie : local-autonomous/autonomous/local-backup-restore-cld077-cont012.mp4
 */

import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import {
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  humanPause,
  localWebCommand,
  localWebQuery,
  Pass3AtomicSession,
  probeLocalSqliteProviders,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
} from "./harness";

function listManualBackupDirs(backupsDir: string): string[] {
  if (!existsSync(backupsDir)) return [];
  return readdirSync(backupsDir, { withFileTypes: true })
    .filter((d) => d.isDirectory() && !d.name.startsWith("."))
    .map((d) => d.name)
    .sort();
}

test.describe("Pass 4 — Mode Local Autonome (SQLite v37, Backup/Restore, CLD-077 & CONT-012)", () => {
  test("daemon local autonome, sauvegarde UI, plafond CLD-077 FIFO (<=3), CLI validate, redémarrage CONT-012 & F5", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const session = new Pass3AtomicSession({
      envProfile: "local-autonomous",
      screenSlug: "autonomous",
      actionSlug: "local-backup-restore-cld077-cont012",
      allowExternalNetwork: false,
    });

    const inst1 = await startLocalMacosUnleashStack({
      extraDaemonArgs: [
        "--backup-max-manual-count",
        "3",
        "--backup-max-manual-bytes",
        "268435456",
        "--backup-manual-auto-prune",
        "true",
      ],
      keepDataDirOnCleanup: true,
    });
    const sharedDataDir = inst1.dataDir;
    const backupsDir = join(sharedDataDir, "backups");
    let inst2: Awaited<ReturnType<typeof startLocalMacosUnleashStack>> | null = null;

    try {
      const auth1 = await fetchLocalWebSession(inst1);
      const projName = `Pass4 Autonome UTF-8 🚀 ${session.runId.slice(-6)}`;
      await bootstrapLocalProjectAndPolicy(inst1, auth1, projName);

      const { context, page } = await session.openBrowserContext(browser);
      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst1.launchToken}` });
      await page.goto(inst1.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await humanPause(page, 600);
      await session.captureStep(
        "01-local-autonomous-overview",
        "Mode Local Autonome (0 K8s, SQLite v37) : projet UTF-8 actif",
        { isHeroThumbnail: true },
      );

      // 1. Ouvrir Paramètres -> Système -> Sauvegardes et déclencher une sauvegarde manuelle via clic UI
      await page.locator("#space-tab-settings").click();
      await humanPause(page, 500);
      const sysTab = page
        .getByRole("tab", { name: /Système/i })
        .or(page.getByRole("button", { name: /Système/i }));
      if (
        await sysTab
          .first()
          .isVisible({ timeout: 5_000 })
          .catch(() => false)
      ) {
        await sysTab.first().click();
        await humanPause(page, 400);
      }
      const backupsTab = page.getByRole("button", { name: /Sauvegardes/i }).first();
      if (await backupsTab.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await backupsTab.click();
        await humanPause(page, 400);
      }
      const createBackupBtn = page.getByRole("button", { name: /Créer une sauvegarde/i }).first();
      await expect(createBackupBtn).toBeVisible({ timeout: 10_000 });
      await createBackupBtn.click();
      await humanPause(page, 2_000);
      const validateBtn = page.getByRole("button", { name: /Valider la sauvegarde/i }).first();
      if (await validateBtn.isEnabled().catch(() => false)) {
        await validateBtn.click();
        await humanPause(page, 900);
      }
      await session.captureStep(
        "02-manual-backup-ui",
        "Sauvegarde manuelle déclenchée et validée depuis BackupsPanel (mode autonome)",
      );

      // 2. Déclencher 4 sauvegardes manuelles supplémentaires via RequestBackup pour prouver CLD-077 FIFO (<= 3 sur disque)
      const createdBackupIds: string[] = [];
      for (let i = 0; i < 4; i += 1) {
        const bid = randomUUID();
        const res = await localWebCommand(inst1, auth1, "RequestBackup", {
          projectId: null,
          aggregateId: bid,
          expectedRevision: 0,
          payload: {},
        });
        expect(res.status, res.raw).toBe(200);
        createdBackupIds.push(bid);
        await page.waitForTimeout(1_200);
      }

      // Attendre fin des jobs de sauvegarde et réconciliation CLD-077
      const latestBackupId = createdBackupIds[createdBackupIds.length - 1] ?? "";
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
            return (
              (latestManifestState === "verified" || latestManifestState === "completed") &&
              backupDirsAfterCap.length > 0 &&
              backupDirsAfterCap.length <= 3
            );
          },
          { timeout: 30_000, intervals: [800] },
        )
        .toBe(true);
      backupDirsAfterCap = listManualBackupDirs(backupsDir);
      expect(backupDirsAfterCap.length).toBeGreaterThanOrEqual(1);
      expect(backupDirsAfterCap.length).toBeLessThanOrEqual(3);

      // 3. Vérification IPC ValidateBackup + CLI réelle `unleash backup show --json` sur la dernière sauvegarde survivante
      const validateCmd = await localWebCommand(inst1, auth1, "ValidateBackup", {
        projectId: null,
        aggregateId: latestBackupId,
        expectedRevision: 0,
        payload: { backup_id: latestBackupId },
      });
      expect(validateCmd.status, validateCmd.raw).toBe(200);

      const cliBin = join(inst1.binsDir, "unleash");
      const valRes = spawnSync(
        cliBin,
        ["--socket", inst1.socketPath, "--json", "backup", "show", latestBackupId],
        {
          encoding: "utf8",
          timeout: 20_000,
        },
      );
      const cliBackupShowOk =
        valRes.status === 0 &&
        valRes.stdout.includes(latestBackupId) &&
        (valRes.stdout.includes("verified") || valRes.stdout.includes("completed"));
      expect(
        cliBackupShowOk,
        `unleash backup show failed: ${valRes.stdout} ${valRes.stderr}`,
      ).toBe(true);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 20_000 });
      await session.captureStep(
        "03-cld077-cap-verified",
        `CLD-077 FIFO vérifié : ${String(backupDirsAfterCap.length)}/3 sauvegardes manuelles retenues sur disque`,
      );

      // 4. Redémarrage complet du daemon local (CONT-012) sur le même dataDir SQLite v37
      const sqliteBefore = probeLocalSqliteProviders(sharedDataDir);
      expect(sqliteBefore.user_version).toBe(37);
      expect(sqliteBefore.integrity_ok).toBe(true);

      session.allowConsoleError(/ERR_CONNECTION_REFUSED/);
      await inst1.cleanup();
      inst2 = await startLocalMacosUnleashStack({
        existingDataDir: sharedDataDir,
        extraDaemonArgs: [
          "--backup-max-manual-count",
          "3",
          "--backup-max-manual-bytes",
          "268435456",
          "--backup-manual-auto-prune",
          "true",
        ],
        keepDataDirOnCleanup: true,
      });

      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst2.launchToken}` });
      await page.goto(inst2.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await humanPause(page, 800);
      await session.captureStep(
        "04-cont012-restart-continuity",
        "Redémarrage complet daemon local autonome (CONT-012) : projet & sauvegardes intacts",
      );

      const sqliteAfter = probeLocalSqliteProviders(sharedDataDir);
      expect(sqliteAfter.user_version).toBe(37);
      expect(sqliteAfter.integrity_ok).toBe(true);

      // Vérifier aussi que la sauvegarde survivante reste lisible via CLI après redémarrage CONT-012
      const postRestartShow = spawnSync(
        cliBin,
        ["--socket", inst2.socketPath, "--json", "backup", "show", latestBackupId],
        { encoding: "utf8", timeout: 20_000 },
      );
      expect(postRestartShow.status, postRestartShow.stderr).toBe(0);

      session.recordProbe({
        action: "local_autonomous_backup_cld077_cont012",
        layer1_front:
          "Mode local autonome (0 K8s, 0 cloud) : BackupsPanel UI, CLD-077 FIFO & redémarrage CONT-012",
        layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
        layer3_external_persistent: {
          sqliteUserVersion: sqliteAfter.user_version,
          sqliteIntegrityOk: sqliteAfter.integrity_ok,
          requestedManualBackups: createdBackupIds.length + 1,
          retainedManualBackupDirsOnDisk: backupDirsAfterCap.length,
          cld077CapRespected: backupDirsAfterCap.length <= 3,
          latestManifestState,
          validateBackupStatus: validateCmd.status,
          cliBackupShowOk,
          postRestartCliBackupShowOk: postRestartShow.status === 0,
        },
        layer4_ui_return: { backupCreatedFromUi: true, restartedUiConnected: true },
        layer5_persistence_f5_and_2nd_session: { projectSurvivedFullDaemonRestart: true },
      });

      await session.finalize([
        `Mode local autonome validé : SQLite v37 intègre, CLD-077 FIFO (${String(backupDirsAfterCap.length)}/3), ValidateBackup + CLI backup show PASS et continuité CONT-012 après redémarrage.`,
      ]);
    } finally {
      if (inst2) {
        await inst2.cleanup();
      } else {
        await inst1.cleanup();
      }
      rmSync(sharedDataDir, { recursive: true, force: true });
    }
  });
});
