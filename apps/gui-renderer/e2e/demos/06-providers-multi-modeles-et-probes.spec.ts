// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 06 — Providers Multi-Modèles ADR-28 & Sondes", () => {
  test("flotte OpenAI, Anthropic, Ollama local_only, LM Studio, sondes et wizard ADR-28", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "06-providers-multi-modeles-et-probes");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("settings");

    const settingsPanel = page.locator("#space-panel-settings");
    const modelsTab = settingsPanel
      .locator('button, [role="tab"]')
      .filter({ hasText: /Modèles|Fournisseurs/i })
      .first();
    if (await modelsTab.isVisible().catch(() => false)) {
      await modelsTab.click();
      await humanPause(page, 1200);
    }

    await expect(settingsPanel.getByTestId("provider-fleet-chart")).toBeVisible({
      timeout: 15_000,
    });
    await expect(settingsPanel.getByTestId("model-cost-chart")).toBeVisible({ timeout: 15_000 });
    await expect(settingsPanel).toContainText(manifest.openaiModel);
    await expect(settingsPanel).toContainText(manifest.anthropicModel);
    await expect(settingsPanel).toContainText(manifest.ollamaModel);
    await humanPause(page, 1700);
    await demo.captureStep(
      1,
      "flotte-multi-providers",
      "Flotte ADR-28 : OpenAI, Anthropic, Ollama local_only et LM Studio",
    );

    const openDetailBtn = settingsPanel
      .locator('[data-testid^="structured-detail-open-provider-"]')
      .first();
    if (await openDetailBtn.isVisible().catch(() => false)) {
      await openDetailBtn.click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "inspection-detail-provider",
        "Inspection des observations de sonde et localité du profil",
      );
      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden({ timeout: 8_000 });
    }

    const wizardBtn = settingsPanel.getByTestId("provider-wizard-open");
    await expect(wizardBtn).toBeVisible({ timeout: 10_000 });
    await wizardBtn.click();

    const modal = page.getByTestId("provider-wizard-modal");
    await expect(modal.getByTestId("provider-wizard-step-1")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 1200);
    await demo.captureStep(
      3,
      "wizard-provider-presets",
      "Assistant ADR-28 : presets Cloud, Ollama/MLX, Auto-hébergé mTLS",
    );

    const ollamaPreset = modal.getByTestId("provider-preset-ollama").first();
    if (await ollamaPreset.isVisible().catch(() => false)) {
      await ollamaPreset.click();
      await humanPause(page, 800);
    }
    await modal.getByTestId("provider-wizard-next").click();
    await expect(modal.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
    await modal.getByTestId("provider-wizard-name").fill("Ollama Audit Loopback");
    await modal
      .getByTestId("provider-wizard-endpoint")
      .fill(manifest.ollamaEndpoint ?? "http://127.0.0.1:11434/");
    await humanPause(page, 1100);

    const detectBtn = modal.getByTestId("provider-wizard-test-detect");
    if (
      (await detectBtn.isVisible().catch(() => false)) &&
      (await detectBtn.isEnabled().catch(() => false))
    ) {
      await detectBtn.click();
      await humanPause(page, 1600);
    }
    await demo.captureStep(
      4,
      "wizard-probe-et-localite",
      "Sonde connect/inventory locale sans repli cloud (local_only)",
    );

    const step3 = modal.getByTestId("provider-wizard-step-3");
    await expect(async () => {
      if (await step3.isVisible().catch(() => false)) {
        return;
      }
      const nextBtn = modal.getByTestId("provider-wizard-next");
      if (
        (await nextBtn.isVisible().catch(() => false)) &&
        (await nextBtn.isEnabled().catch(() => false))
      ) {
        await nextBtn.click();
      }
      expect(await step3.isVisible().catch(() => false)).toBe(true);
    }).toPass({ timeout: 25_000 });
    await expect(step3).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 1200);
    await demo.captureStep(
      5,
      "wizard-tarifs-et-resume",
      "Politique tarifaire ADR-28 et résumé de création",
    );

    await modal
      .getByRole("button", { name: /Fermer|Annuler/i })
      .first()
      .click();

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "06 — Providers Multi-Modèles ADR-28 & Sondes",
      promise:
        "Catalogue ADR-28 multi-fournisseurs (OpenAI, Anthropic, Ollama local_only avec smollm2:135m live, LM Studio), graphiques flotte/coûts et assistant de configuration avec sonde sans repli cloud.",
      deploymentMode: "Local natif (unleashd + unleash-web + Ollama loopback)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: [manifest.openaiModel, manifest.anthropicModel, manifest.ollamaModel],
      specFile: "apps/gui-renderer/e2e/demos/06-providers-multi-modeles-et-probes.spec.ts",
    });
  });
});
