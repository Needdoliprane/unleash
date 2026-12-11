// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 02 — Workflow Simple (Wizard & Run Live)", () => {
  test("création guidée Wizard Palier 1, publication et suivi live WorkflowRunFlowChart", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "02-workflow-simple-declaration-et-run");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("workflows");

    const panel = page.locator("#space-panel-workflows");
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(
      1,
      "workflows-accueil",
      "Espace Workflows avec gabarits et bibliothèque",
    );

    const wizardBtn = panel.getByTestId("workflow-wizard-open").first();
    await expect(wizardBtn).toBeVisible({ timeout: 10_000 });
    await wizardBtn.click();

    const modal = page.getByTestId("workflow-wizard-modal");
    await expect(modal).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 1300);
    await demo.captureStep(2, "wizard-palier-1", "Assistant de création de workflow guidé");

    const firstTemplate = modal.locator('[data-testid^="workflow-template-"]').first();
    if (await firstTemplate.isVisible().catch(() => false)) {
      await firstTemplate.click();
      await humanPause(page, 900);
    }

    const nextBtn = modal.getByTestId("workflow-wizard-next");
    for (let step = 0; step < 4; step += 1) {
      if (
        await modal
          .getByTestId("workflow-wizard-save")
          .isVisible()
          .catch(() => false)
      ) {
        break;
      }
      if (await nextBtn.isVisible().catch(() => false)) {
        await nextBtn.click();
        await humanPause(page, 900);
      }
    }
    await demo.captureStep(3, "wizard-validation-apercu", "Aperçu et étapes du workflow guidé");

    const saveBtn = modal.getByTestId("workflow-wizard-save");
    await expect(saveBtn).toBeVisible({ timeout: 10_000 });
    await saveBtn.click();
    await expect(modal).toBeHidden({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(4, "brouillon-enregistre", "Brouillon enregistré et inspectable");

    const validateBtn = panel.getByRole("button", { name: /^Valider$/i }).first();
    if (await validateBtn.isVisible().catch(() => false)) {
      await validateBtn.click();
      await expect(panel.getByTestId("workflow-validation-report")).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(5, "rapport-validation", "Rapport de validation structurelle complet");
    }

    const runsTab = panel.getByRole("button", { name: /^Exécutions$/i }).first();
    if (await runsTab.isVisible().catch(() => false)) {
      await runsTab.click();
      await humanPause(page, 1000);
    }

    const openRunBtn = panel.getByRole("button", { name: /Ouvrir le run/i }).first();
    await expect(openRunBtn).toBeVisible({ timeout: 15_000 });
    await openRunBtn.click();
    await humanPause(page, 1600);

    const flowChart = panel.getByTestId("workflow-run-flow-chart");
    await expect(flowChart).toBeVisible({ timeout: 15_000 });
    await expect(panel.getByTestId("workflow-run-state")).toBeVisible({ timeout: 10_000 });
    const runDetailGraphs = panel.locator(".workflow-run-detail-graphs").first();
    if (await runDetailGraphs.isVisible().catch(() => false)) {
      await runDetailGraphs.scrollIntoViewIfNeeded();
      await humanPause(page, 900);
    }
    await demo.captureStep(
      6,
      "run-live-flowchart",
      "Suivi live SSE et graphe WorkflowRunFlowChart",
    );

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "02 — Workflow Simple (Wizard & Run Live)",
      promise:
        "Déclaration guidée pas à pas via WorkflowCreationWizard (Palier 1), validation déterministe, et inspection temps réel d'une exécution avec WorkflowRunFlowChart.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: [manifest.openaiModel],
      specFile: "apps/gui-renderer/e2e/demos/02-workflow-simple-declaration-et-run.spec.ts",
    });
  });
});
