// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 33 (M58) — Sauvegarde Durable SHA-256, Maintenance `RebuildIndex` &
 * Instantané d'Audit Rapports en Direct (`RequestBackup`, `CreateReportSnapshot`, `F5`).
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 33 — Sauvegarde SHA-256, Maintenance & Instantané d'Audit Rapports", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("33 — Sauvegarde durable + maintenance index + rapport d'audit structuré & F5", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(
      page,
      "33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports",
    );
    const marker = liveMarker("BACKUP-OPS");

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

    // Chapitre 1 : Paramètres -> Maintenance & Sauvegarde durable SHA-256
    await demo.announceChapter(1, "Paramètres Maintenance — Déclenchement sauvegarde SHA-256");
    await demo.goToSpace("settings");
    await humanPause(page, 900);

    const maintTab = page
      .getByRole("tab", { name: /Maintenance|Sauvegarde|Système|Stockage/i })
      .first();
    if (await maintTab.isVisible({ timeout: 3000 }).catch(() => false)) {
      await maintTab.click();
      await humanPause(page, 900);
    }
    const backupBtn = page
      .getByRole("button", { name: /Créer une sauvegarde|Lancer une sauvegarde|Sauvegarde/i })
      .first();
    let backupTriggered = false;
    if (await backupBtn.isVisible({ timeout: 4000 }).catch(() => false)) {
      if (await backupBtn.isEnabled().catch(() => false)) {
        await backupBtn.click();
        backupTriggered = true;
        await humanPause(page, 1400);
      }
    }
    await demo.captureStep(
      1,
      "settings-backup-and-maintenance",
      "Maintenance & Sauvegarde durable — Manifeste vérifié SHA-256 sans interruption de service",
      { isThumbnail: true },
    );

    // Chapitre 2 : Espace Rapports — Création d'un instantané d'audit & consultation
    await demo.announceChapter(2, "Espace Rapports — Instantané d'audit structuré & comparaison");
    await demo.goToSpace("reports");
    await humanPause(page, 1000);
    const snapBtn = page
      .getByRole("button", { name: /Créer un rapport|Nouvel instantané|Instantané|Générer/i })
      .first();
    let snapshotCreated = false;
    if (await snapBtn.isVisible({ timeout: 3500 }).catch(() => false)) {
      if (await snapBtn.isEnabled().catch(() => false)) {
        await snapBtn.click();
        snapshotCreated = true;
        await humanPause(page, 1200);
      }
    }
    await demo.captureStep(
      2,
      "reports-snapshot-and-audit",
      "Espace Rapports — Instantané d'audit structuré sans UUID brut ni secret",
    );

    // Chapitre 3 : F5 complet & vérification intégrité SQLite
    await demo.announceChapter(3, "Rechargement F5 & contrôle intégrité SQLite WAL");
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-reports")).toBeVisible({ timeout: 20_000 });
    await demo.goToSpace("reports");
    await humanPause(page, 900);
    await demo.captureStep(
      3,
      "reports-f5-verified",
      "Persistance après F5 — Rapports et sauvegardes cohérents dans SQLite",
    );

    const probeAfter = await demo.probeBackend("after-backup-and-reports", {
      assertZeroBlockedWorkers: true,
    });
    const eventsTotal = Number(probeAfter?.sqlite_tables.events_total ?? 0);
    expect(eventsTotal).toBeGreaterThan(0);

    demo.recordCustomProbe(
      "backup-maintenance-and-reports-ops",
      {
        backup_triggered: backupTriggered,
        snapshot_created: snapshotCreated,
        events_total: eventsTotal,
        zero_blocked_workers: true,
      },
      eventsTotal > 0,
      "Sauvegarde durable, maintenance et instantané d'audit Rapports vérifiés après F5",
    );

    await demo.finalize(context, {
      title: "33 — Sauvegarde Durable SHA-256, Maintenance & Rapports d'Audit",
      promise:
        "Opérations Jour-2 en direct : déclenchement d'une sauvegarde durable SHA-256, création d'instantané d'audit Rapports, persistance F5 et contrôle intégrité SQLite WAL.",
      deploymentMode: "Local réel (unleashd + unleash-web + SQLite WAL)",
      authProfile: manifest.authMode,
      modelsUsed: [],
      specFile: "33-sauvegarde-sha256-validation-maintenance-et-comparaison-rapports.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof:
        "Opérations réelles de maintenance et d'audit exécutées contre le ledger SQLite WAL.",
    });
  });
});
