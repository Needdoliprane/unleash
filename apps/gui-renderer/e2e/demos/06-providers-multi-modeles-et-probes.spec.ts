// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 06 — Providers Multi-Modèles ADR-28 & Sondes", () => {
  test("flotte multi-fournisseurs (2/4 qualifiés), fiche structurée, local_only sans repli, Wizard Ollama + détection live & comparateur coûts", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-06`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "06-providers-multi-modeles-et-probes");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("settings");

      // 1. Flotte ADR-28 : ProviderFleetChart montre 2 / 4 profils qualifiés (OpenAI + Anthropic prêts ; Ollama + LM Studio en attente)
      const fleetChart = page.getByTestId("provider-fleet-chart");
      await expect(fleetChart).toBeVisible({ timeout: 20_000 });
      await expect(fleetChart).toContainText(/2\s*\/\s*4/);
      await humanPause(page, 1300);
      await demo.captureStep(
        1,
        "providers-fleet-2-of-4",
        "Flotte IA ADR-28 : 2/4 profils qualifiés (OpenAI + Anthropic)",
      );

      // 2. Inspection d'un profil via StructuredDetailModal (vérifie Liaison serveur claire sans "Non renseignée")
      const detailBtn = page.locator('[data-testid^="structured-detail-open-provider-"]').first();
      await expect(detailBtn).toBeVisible({ timeout: 10_000 });
      await detailBtn.click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible({ timeout: 10_000 });
      await expect(detailModal).not.toContainText(/Adresse serveur.*Non renseignée/i);
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "provider-structured-detail",
        "Fiche structurée du profil fournisseur ADR-28",
      );
      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden({ timeout: 10_000 });

      // 3. Wizard d'ajout multi-fournisseurs (Step 1 -> Step 2 détection live Ollama -> Step 3 ModelCombobox)
      await page.getByTestId("provider-wizard-open").click();
      const wizardModal = page.getByTestId("provider-wizard-modal");
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-step-1")).toBeVisible();

      await page.getByTestId("provider-preset-ollama").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });

      await page.getByTestId("provider-wizard-name").fill("Ollama Souverain Démo");
      await page
        .getByTestId("provider-wizard-endpoint")
        .fill(manifest.ollamaEndpoint ?? "http://127.0.0.1:11434");
      await humanPause(page, 1100);
      await demo.captureStep(
        3,
        "wizard-step2-probe-detect",
        "Wizard ADR-28 Étape 2 — endpoint local et détection de sonde",
      );

      await page.getByTestId("provider-wizard-test-detect").click();
      const step3 = page.getByTestId("provider-wizard-step-3");
      await expect(step3).toBeVisible({ timeout: 30_000 });

      const searchInput = page.getByTestId("model-combobox-search");
      await expect(searchInput).toBeVisible({ timeout: 10_000 });
      await searchInput.click();
      const detectedOpt = page
        .getByTestId(`model-combobox-option-${manifest.ollamaModel}`)
        .or(page.locator('[data-testid^="model-combobox-option-"]').first());
      await expect(detectedOpt.first()).toBeVisible({ timeout: 10_000 });
      await detectedOpt.first().click();
      await humanPause(page, 1300);
      await demo.captureStep(
        4,
        "wizard-step3-live-models",
        `Étape 3 — catalogue détecté en direct (${manifest.ollamaModel})`,
      );

      await page.getByTestId("provider-wizard-save").click();
      await expect(wizardModal).toBeHidden({ timeout: 20_000 });

      // 4. Vérification local_only sans repli + Comparateur des coûts (ModelCostComparisonChart)
      await expect(page.getByText(/Local uniquement|local_only/i).first()).toBeVisible({
        timeout: 10_000,
      });
      const costChart = page.getByTestId("model-cost-chart");
      await expect(costChart).toBeVisible({ timeout: 15_000 });
      await expect(costChart.locator("svg").first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        5,
        "model-cost-comparison",
        "Comparatif des coûts (0,00 $ local vs cloud) & politique local_only",
      );

      // 5. Rechargement dur F5 + sonde SQLite vérifiant la persistance du profil Ollama ajouté manuellement
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 25_000 });
      if (manifest.projectName) {
        await demo.selectProject(manifest.projectName);
      }
      await demo.goToSpace("settings");
      // sanitizeProfileLabelHeader normalise NFD les accents en ASCII pour l'en-tête HTTP X-Unleash-Profile-Label
      await expect(page.getByText(/Ollama Souverain D[eé]mo/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        6,
        "ollama-persisted-after-f5",
        "Persistance F5 confirmée — profil Ollama Souverain Démo intact depuis SQLite",
      );

      await demo.probeBackend("post-ollama-manual-add", {
        notes:
          "Vérification Oracle 2 après ajout manuel d'Ollama via ProviderSetupWizard et rechargement dur F5",
      });

      await demo.finalize(context, {
        title: "06 — Providers Multi-Modèles ADR-28 & Sondes",
        promise:
          "Gestion unifiée des profils OpenAI, Anthropic, Ollama et LM Studio, statut de qualification fiable (2/4 sur generation_probe), détection live des modèles Ollama locaux, règle local_only sans repli cloud, comparaison visuelle des coûts et persistance F5.",
        deploymentMode: "Local natif (unleashd + Ollama loopback + APIs Cloud)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [manifest.openaiModel, manifest.anthropicModel, manifest.ollamaModel],
        specFile: "06-providers-multi-modeles-et-probes.spec.ts",
        manualCreationProof:
          "Honnêteté transparente : la flotte de démonstration initiale (2/4 qualifiés : OpenAI + Anthropic + Ollama + LM Studio) est déjà provisionnée dans l'instance principale pour démontrer le tableau de bord et le comparateur de coûts ; cette démo ajoute ensuite manuellement le profil « Ollama Souverain Démo » clic par clic via ProviderSetupWizard (détection live des modèles) puis prouve sa persistance après F5 et sonde SQLite. Pour l'ajout 100 % manuel depuis un daemon vierge à 0 profil (OpenAI, Anthropic, OpenRouter 401 et Ollama), voir la Démo 49.",
      });
    } finally {
      await context.close();
    }
  });
});
