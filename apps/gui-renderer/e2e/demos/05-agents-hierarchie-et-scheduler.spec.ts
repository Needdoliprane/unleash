// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 05 — Hiérarchie d'Agents N+2/N+1/N & Scheduler", () => {
  test("création et délégation d'agent, missions/échanges, jauge 5/50 et coûts", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "05-agents-hierarchie-et-scheduler");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("agents");

    const agentsPanel = page.locator("#space-panel-agents");
    await expect(agentsPanel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(1, "hierarchie-agents", "Vue Agents N+2 / N+1 / N et quotas");

    const createDetails = agentsPanel
      .locator("details summary")
      .filter({ hasText: /Créer un agent/i })
      .first();
    if (await createDetails.isVisible().catch(() => false)) {
      await createDetails.click();
      await humanPause(page, 1000);
    }
    const nameField = agentsPanel.getByLabel(/Nom de l’agent/i).first();
    if (await nameField.isVisible().catch(() => false)) {
      await nameField.fill("Analyste Trésorerie N");
      await humanPause(page, 800);
      await demo.captureStep(2, "creation-agent", "Création d'un sous-agent avec budget et modèle");
      const createSubmit = agentsPanel.locator('form button[type="submit"]').first();
      if (await createSubmit.isEnabled().catch(() => false)) {
        await createSubmit.click();
        await humanPause(page, 1400);
      }
    }

    const dirSummary = agentsPanel
      .locator("details summary")
      .filter({ hasText: /Liste et détails techniques des agents/i })
      .first();
    await dirSummary.scrollIntoViewIfNeeded();
    await dirSummary.click();
    await humanPause(page, 1200);
    await demo.captureStep(3, "arbre-hierarchie", "Arborescence hiérarchique complète des agents");

    await demo.goToSpace("conversations");
    const missionsPanel = page.locator("#space-panel-conversations");
    await expect(missionsPanel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    const depsSummary = missionsPanel
      .locator("details summary")
      .filter({ hasText: /Dépendances de la mission/i })
      .first();
    if (await depsSummary.isVisible().catch(() => false)) {
      await depsSummary.click();
      await humanPause(page, 900);
    }
    await demo.captureStep(
      4,
      "missions-et-echanges",
      "Missions déléguées, échanges structurés et dépendances",
    );

    await demo.goToSpace("overview");
    const overviewPanel = page.locator("#space-panel-overview");
    await expect(overviewPanel.getByTestId("capacity-gauge-chart")).toBeVisible({
      timeout: 15_000,
    });
    await expect(overviewPanel.getByTestId("overview-activity-chart")).toBeVisible({
      timeout: 15_000,
    });
    await humanPause(page, 1400);
    await demo.captureStep(
      5,
      "jauge-capacite-et-activite",
      "Jauge d'admission globale 5/50 et activité consolidée",
    );

    await demo.goToSpace("settings");
    const settingsPanel = page.locator("#space-panel-settings");
    await settingsPanel
      .locator('[role="tab"]')
      .filter({ hasText: /Budgets/i })
      .first()
      .click();
    await expect(settingsPanel.getByTestId("budget-allocation-chart")).toBeVisible({
      timeout: 15_000,
    });
    await humanPause(page, 1500);
    await demo.captureStep(6, "allocation-budgetaire", "Répartition budgétaire globale et projets");

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "05 — Hiérarchie d'Agents N+2/N+1/N & Scheduler",
      promise:
        "Organisation hiérarchique N+2/N+1/N, création d'agent et délégation de mission, suivi des échanges et métriques de capacité globale (5/50) et allocation budgétaire.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: [manifest.openaiModel],
      specFile: "apps/gui-renderer/e2e/demos/05-agents-hierarchie-et-scheduler.spec.ts",
    });
  });
});
