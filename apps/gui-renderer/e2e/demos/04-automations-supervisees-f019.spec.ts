// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 04 — Automatisations Supervisées & Replay F019", () => {
  test("assistant guidé F019, import/replay CSV déterministe model_policy=forbidden et timeline", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "04-automations-supervisees-f019");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("workflows");

    const panel = page.locator("#space-panel-workflows");
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await panel
      .getByRole("button", { name: /^Automatisations$/i })
      .first()
      .click();
    await expect(panel.getByTestId("q20-guide-heading")).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(1, "automations-guide-f019", "Assistant guidé d'automatisations F019");

    const otherTpl = panel.getByTestId("q20-other-templates");
    if (await otherTpl.isVisible().catch(() => false)) {
      await otherTpl.locator("summary").click();
      await humanPause(page, 900);
    }
    const csvTplBtn = panel.getByRole("button", { name: /CSV|Rapprocher/i }).first();
    if (await csvTplBtn.isVisible().catch(() => false)) {
      await csvTplBtn.click();
      await humanPause(page, 1000);
    }

    const nameInput = panel.locator('input[placeholder*="Nom"], input[type="text"]').first();
    if (await nameInput.isVisible().catch(() => false)) {
      await nameInput.fill("Rapprochement quotidien écritures FinOps");
      await humanPause(page, 800);
    }
    const saveDraftBtn = panel
      .getByRole("button", { name: /Créer le brouillon|Enregistrer le brouillon/i })
      .first();
    if (
      (await saveDraftBtn.isVisible().catch(() => false)) &&
      (await saveDraftBtn.isEnabled().catch(() => false))
    ) {
      await saveDraftBtn.click();
      await humanPause(page, 1200);
    }

    const validateDraftBtn = panel.getByRole("button", { name: /Valider/i }).first();
    if (
      (await validateDraftBtn.isVisible().catch(() => false)) &&
      (await validateDraftBtn.isEnabled().catch(() => false))
    ) {
      await validateDraftBtn.click();
      await humanPause(page, 1200);
    }
    await demo.captureStep(
      2,
      "validation-automatisation",
      "Validation contractuelle de la procédure",
    );

    const csvDetails = panel
      .locator("details summary")
      .filter({ hasText: /Préparer les données CSV/i })
      .first();
    await csvDetails.scrollIntoViewIfNeeded();
    await csvDetails.click();
    await humanPause(page, 1200);

    await expect(panel.getByTestId("csv-interactive-editor")).toBeVisible({ timeout: 10_000 });
    await demo.captureStep(
      3,
      "editeur-csv-replay-sans-modele",
      "Import CSV & préparation déterministe sans appel modèle (model_policy=forbidden)",
    );

    const evalBtn = panel.getByRole("button", { name: /Évaluer|Lancer|Préparer/i }).last();
    if (
      (await evalBtn.isVisible().catch(() => false)) &&
      (await evalBtn.isEnabled().catch(() => false))
    ) {
      await evalBtn.click();
      await humanPause(page, 1500);
    }
    await demo.captureStep(
      4,
      "evaluation-automatisation",
      "Évaluation et contrôle d'automatisation supervisée",
    );

    await demo.goToSpace("activity");
    const actPanel = page.locator("#space-panel-activity");
    await expect(actPanel.getByTestId("timeline-scroll")).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1500);
    await demo.captureStep(
      5,
      "timeline-historique-f019",
      "Journal SSE temps réel et historique d'automatisation",
    );

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "04 — Automatisations Supervisées & Replay F019",
      promise:
        "Création guidée d'automatisation F019, préparation de rejeu déterministe CSV (model_policy=forbidden sans appel LLM), évaluation et traçabilité timeline.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: ["Aucun (replay déterministe model_policy=forbidden)"],
      specFile: "apps/gui-renderer/e2e/demos/04-automations-supervisees-f019.spec.ts",
    });
  });
});
