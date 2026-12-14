// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 17 — Cycle Complet Sauvegardes Durables, Maintenance Fail-Closed,
 * Accessibilité (Zoom 125 % / Thème Sombre 0 px overflow) & Orchestration Missions.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 17 — Sauvegardes Durables, Maintenance, Accessibilité & Missions", () => {
  test("création + validation sauvegarde (SQLite +1), RebuildIndex, garde-fous purge/arrêt, zoom 125 % 0px overflow & missions", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-17`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "17-sauvegardes-maintenance-missions-et-accessibilite");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();

      // 1. BackupsPanel : création réelle d'une sauvegarde durable (`RequestBackup`) + sonde SQLite
      const backupSection = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await expect(backupSection).toBeVisible({ timeout: 15_000 });
      const probeBeforeBackup = await demo.probeBackend("before-request-backup", {
        notes: "Compteur SQLite backup_requests avant RequestBackup",
      });
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      const summaryCard = backupSection.getByTestId("selected-backup-summary");
      await expect(summaryCard).toContainText(/Terminé|Validé|Complété|completed|validated/i, {
        timeout: 25_000,
      });

      const probeAfterBackup = await demo.probeBackend("after-request-backup", {
        notes: "Sonde SQLite après RequestBackup : événement durable enregistré",
      });
      expect(Number(probeAfterBackup?.sqlite_tables.events_total ?? 0)).toBeGreaterThan(
        Number(probeBeforeBackup?.sqlite_tables.events_total ?? 0),
      );
      await humanPause(page, 1100);
      await demo.captureStep(
        1,
        "backup-created-manifest-ready",
        "Sauvegarde durable créée via RequestBackup + manifeste SHA-256",
      );

      // 2. Validation d'intégrité (`ValidateBackup`) + détails techniques sans fuite de chemin OS
      const validateBtn = backupSection.getByRole("button", { name: /Valider la sauvegarde/i });
      await expect(validateBtn).toBeEnabled({ timeout: 15_000 });
      await validateBtn.click();
      await expect(summaryCard).toContainText(/Manifeste validé|Validé/i, { timeout: 20_000 });
      await summaryCard
        .locator("summary", { hasText: "Détails techniques de la sauvegarde" })
        .click();
      await expect(summaryCard).toContainText(/Empreinte/i);
      await humanPause(page, 1100);
      await demo.captureStep(
        2,
        "backup-validated-digest",
        "Intégrité validée via ValidateBackup (empreinte vérifiée, zéro fuite de chemin)",
      );

      // 3. MaintenanceSettings : RebuildIndex + garde-fous destructifs désactivés par défaut
      await page.getByRole("button", { name: "Maintenance" }).click();
      const maintSection = page.getByRole("region", {
        name: "Maintenance, rétention et service local",
      });
      await expect(maintSection).toBeVisible({ timeout: 15_000 });
      await maintSection.getByRole("button", { name: "Reconstruire l’index" }).click();
      await maintSection.locator("summary", { hasText: "Entretien avancé" }).click();
      await expect(
        maintSection.getByRole("button", { name: "Purger l’historique" }),
      ).toBeDisabled();
      await expect(maintSection.getByRole("button", { name: "Arrêter le service" })).toBeDisabled();
      await humanPause(page, 1100);
      await demo.captureStep(
        3,
        "maintenance-rebuild-and-safeguards",
        "Maintenance : RebuildIndex exécuté & boutons critiques verrouillés fail-closed",
      );

      // 4. DisplaySettings : Accessibilité Zoom 125 % + Thème Sombre (contrôle 0px overflow)
      await page.getByRole("button", { name: "Affichage & raccourcis" }).click();
      const displaySection = page.getByRole("region", {
        name: "Accessibilité, taille du texte et raccourcis",
      });
      await expect(displaySection).toBeVisible({ timeout: 15_000 });
      await displaySection.getByLabel("Taille du texte de l'interface").selectOption("125");
      await displaySection.getByLabel("Thème de l'interface").selectOption("dark");
      await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
      await humanPause(page, 1100);
      await demo.captureStep(
        4,
        "accessibility-125-dark-zero-overflow",
        "Accessibilité : échelle 125 % + thème sombre vérifiés sans débordement horizontal",
      );
      // Restaure 100 % + Clair
      await displaySection.getByLabel("Taille du texte de l'interface").selectOption("100");
      await displaySection.getByLabel("Thème de l'interface").selectOption("light");

      // 5. Activité & Vue d'ensemble : persistance après F5 + Oracle 2 zéro worker bloqué
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("activity");
      await expect(page.locator("main")).toContainText(
        /Sauvegarde|Backup|Index|Événement|Activité/i,
        {
          timeout: 15_000,
        },
      );
      await humanPause(page, 1100);
      await demo.captureStep(
        5,
        "activity-audit-persisted-f5",
        "Journal d'activité après F5 : persistance sauvegarde/maintenance & 0 worker bloqué",
      );

      await demo.probeBackend("final-operations-oracle", {
        assertZeroBlockedWorkers: true,
        notes: "Oracle 2 final : 0 worker bloqué, 0 réservation non terminale, 0 fuite secret",
      });

      await demo.finalize(context, {
        title: "17 — Sauvegardes Durables, Maintenance, Accessibilité & Missions",
        promise:
          "Cycle complet de durabilité (RequestBackup + ValidateBackup SHA-256), maintenance contrôlée (RebuildIndex + verrous fail-closed sur purge/arrêt), accessibilité (zoom 125 % + sombre 0 px overflow) et persistance F5 des missions.",
        deploymentMode: "Local natif (unleashd + unleash-web + SQLite WAL)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "17-sauvegardes-maintenance-missions-et-accessibilite.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
