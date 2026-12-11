// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

async function setGuardMode(
  controlUrl: string,
  mode: "allow" | "deny" | "require_approval" | "offline" | "online",
  request: import("@playwright/test").APIRequestContext,
) {
  const resp = await request.post(`${controlUrl}/guard/mode`, {
    data: { mode },
  });
  expect(resp.ok()).toBe(true);
}

test.describe("Demo 08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation", () => {
  test("allow, deny fail-closed, require_approval (Phase 1 -> Approbation -> Phase 2) et kill-switch", async ({
    page,
    context,
    request,
  }) => {
    const manifest = readDemoManifest();
    const controlUrl = manifest.demoControlUrl ?? manifest.guardControlUrl;
    if (!controlUrl) {
      throw new Error("demoControlUrl / guardControlUrl requis pour Demo 08.");
    }

    const demo = new DemoSession(page, "08-guardport-securite-et-approbation");
    demo.allowHttpError({ status: 403, urlPattern: /\/api\/v1\/command\/RequestBackup/ });
    demo.allowHttpError({ status: 503, urlPattern: /\/api\/v1\/command\/RequestBackup/ });
    demo.allowConsoleError(/403|503|CapabilityDenied|GuardPort/i);
    await demo.attach();

    await setGuardMode(controlUrl, "online", request);
    await setGuardMode(controlUrl, "allow", request);

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("settings");

    const settingsPanel = page.locator("#space-panel-settings");
    const guardTab = settingsPanel
      .locator('button, [role="tab"]')
      .filter({ hasText: /Sécurité|Garde/i })
      .first();
    if (await guardTab.isVisible().catch(() => false)) {
      await guardTab.click();
      await humanPause(page, 1200);
    }
    await expect(settingsPanel).toContainText(/AI-Guard|GuardPort|approbation/i, {
      timeout: 15_000,
    });
    await demo.captureStep(
      1,
      "guardport-allow-config",
      "Configuration AI-Guard GuardPort v1.1 TLS active",
    );

    await demo.goToSpace("activity");
    const actPanel = page.locator("#space-panel-activity");
    const backupsSummary = actPanel
      .locator("details summary")
      .filter({ hasText: /Sauvegardes et restauration/i })
      .first();
    await backupsSummary.scrollIntoViewIfNeeded();
    if ((await backupsSummary.locator("..").getAttribute("open")) === null) {
      await backupsSummary.click();
      await humanPause(page, 900);
    }
    await actPanel
      .getByRole("button", { name: /Créer une sauvegarde/i })
      .first()
      .click();
    await expect(actPanel.getByTestId("selected-backup-summary")).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(
      2,
      "action-autorisee-allow",
      "Décision GuardPort allow : action exécutée et tracée",
    );

    await setGuardMode(controlUrl, "deny", request);
    await actPanel
      .getByRole("button", { name: /Créer une sauvegarde/i })
      .first()
      .click();
    await expect(actPanel.getByTestId("selected-backup-summary")).toContainText(
      /blocage|refus|authorization_denied|blocked/i,
      { timeout: 15_000 },
    );
    await humanPause(page, 1200);
    await demo.captureStep(
      3,
      "refus-fail-closed-deny",
      "Décision GuardPort deny : refus immédiat fail-closed",
    );

    await setGuardMode(controlUrl, "require_approval", request);
    await actPanel
      .getByRole("button", { name: /Créer une sauvegarde/i })
      .first()
      .click();
    await expect(actPanel.getByTestId("selected-backup-summary")).toContainText(
      /blocage|attente|requested|blocked|approbation|approval/i,
      { timeout: 15_000 },
    );
    await humanPause(page, 1200);
    await demo.captureStep(
      4,
      "phase1-attente-approbation",
      "Phase 1 GuardPort : action suspendue en attente d'approbation humaine",
    );
    const techSummary = actPanel
      .getByTestId("selected-backup-summary")
      .locator("details summary")
      .first();
    if (await techSummary.isVisible().catch(() => false)) {
      await techSummary.click();
    }
    const idLine = await actPanel
      .getByTestId("selected-backup-summary")
      .locator("text=/Identifiant\\s+[0-9a-f-]{36}/i")
      .first()
      .innerText()
      .catch(() => "");
    const pendingBackupId = idLine.match(/[0-9a-f-]{36}/i)?.[0] ?? null;

    await demo.goToSpace("settings");
    if (await guardTab.isVisible().catch(() => false)) {
      await guardTab.click();
      await humanPause(page, 900);
    }
    const approvalSubBtn = settingsPanel
      .getByRole("button", { name: /^Protection et approbations$/i })
      .first();
    if (await approvalSubBtn.isVisible().catch(() => false)) {
      await approvalSubBtn.click();
      await humanPause(page, 800);
    }

    const examineBtn = settingsPanel.getByRole("button", { name: /^Examiner$/i }).first();
    const refreshGuard = settingsPanel
      .getByRole("button", { name: /Actualiser les protections/i })
      .first();
    await expect(async () => {
      if (await examineBtn.isVisible().catch(() => false)) {
        return;
      }
      if (await refreshGuard.isVisible().catch(() => false)) {
        await refreshGuard.click();
      }
      expect(await examineBtn.isVisible().catch(() => false)).toBe(true);
    }).toPass({ timeout: 20_000 });
    await expect(examineBtn).toBeVisible({ timeout: 5_000 });
    await examineBtn.click();

    const examinePanel = settingsPanel.getByTestId("approval-examine-panel");
    await expect(examinePanel).toBeVisible({ timeout: 10_000 });
    await examinePanel
      .getByLabel(/Motif décision approbation/i)
      .fill("Validation RSSI pour sauvegarde planifiée après contrôle de portée.");
    await humanPause(page, 1200);
    await demo.captureStep(
      5,
      "modale-approbation-guardport",
      "Examen opérateur et motif obligatoire dans GuardSettings",
    );

    await setGuardMode(controlUrl, "allow", request);
    await examinePanel.getByRole("button", { name: /^Approuver$/i }).click();
    await expect(examinePanel).toBeHidden({ timeout: 15_000 });
    await demo.goToSpace("activity");
    const backupsSummaryAfter = actPanel
      .locator("details summary")
      .filter({ hasText: /Sauvegardes et restauration/i })
      .first();
    await backupsSummaryAfter.scrollIntoViewIfNeeded();
    if ((await backupsSummaryAfter.locator("..").getAttribute("open")) === null) {
      await backupsSummaryAfter.click();
      await humanPause(page, 800);
    }
    if (pendingBackupId) {
      const manualSummary = actPanel
        .locator("details summary")
        .filter({ hasText: /Choisir une sauvegarde par identifiant/i })
        .first();
      if (await manualSummary.isVisible().catch(() => false)) {
        if ((await manualSummary.locator("..").getAttribute("open")) === null) {
          await manualSummary.click();
        }
        await actPanel.getByLabel(/Identifiant de sauvegarde/i).fill(pendingBackupId);
      }
    }
    await expect(actPanel.getByTestId("selected-backup-summary")).toContainText(
      /Terminée|completed|Validée/i,
      { timeout: 15_000 },
    );
    await humanPause(page, 1400);
    await demo.captureStep(
      6,
      "phase2-approbation-executee",
      "Phase 2 résolue après approbation : exécution unique complétée",
    );

    await setGuardMode(controlUrl, "offline", request);
    await page.getByTestId("global-health-pill").click();
    await expect(page.getByTestId("global-health-popover")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByTestId("global-health-status-guard")).toContainText(/à vérifier/i, {
      timeout: 10_000,
    });
    await humanPause(page, 1500);
    await demo.captureStep(
      7,
      "kill-switch-offline",
      "Kill-switch GuardPort injoignable : indicateur dégradé et blocage fail-closed",
    );
    await page.keyboard.press("Escape");

    await setGuardMode(controlUrl, "online", request);
    await setGuardMode(controlUrl, "allow", request);

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation",
      promise:
        "Cycle complet ActionBroker <-> GuardPort v1.1 HTTPS/HMAC : allow, deny fail-closed, require_approval (Phase 1 -> approbation humaine -> Phase 2 unique) et kill-switch offline.",
      deploymentMode: "Local natif + serveur GuardPort v1.1 HTTPS/HMAC réel",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: ["Aucun (gouvernance ActionBroker & GuardPort v1.1)"],
      specFile: "apps/gui-renderer/e2e/demos/08-guardport-securite-et-approbation.spec.ts",
    });
  });
});
