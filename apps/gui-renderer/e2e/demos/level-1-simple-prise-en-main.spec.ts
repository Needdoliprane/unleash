// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Palier 1 — Prise en main simple (2 étapes, Dry-Run, exécution et Chat LLM réel)", () => {
  test("charge le preset Débutant en 1 clic, simule en Dry-Run, exécute et pose une question live à OpenAI gpt-4o-mini", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "level-1-simple-prise-en-main");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");

      // 1. Ouvrir Brouillons & Validation -> galerie 4 paliers -> charger Débutant (2 étapes) en 1 clic
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      const gallery = page.getByTestId("workflow-tier-gallery");
      await expect(gallery).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1000);
      await demo.captureStep(
        1,
        "tier-gallery-4-levels",
        "Galerie des 4 paliers — prise en main immédiate",
      );

      const loadTier1Btn = page.getByTestId("tier-preset-load-tier-1-debutant");
      await expect(loadTier1Btn).toBeEnabled({ timeout: 10_000 });
      await loadTier1Btn.click();

      const summary = page.getByTestId("workflow-scale-summary");
      await expect(summary).toBeVisible({ timeout: 15_000 });
      await expect(summary).toContainText("2 actions");

      // 2. Simulation Dry-Run pré-exécution sans consommer d'exécution réelle
      const dryRunBtn = page.getByTestId("workflow-dry-run-button");
      await expect(dryRunBtn).toBeEnabled({ timeout: 15_000 });
      await dryRunBtn.click();

      const dryRunCard = page.getByTestId("workflow-dry-run-card");
      await expect(dryRunCard).toBeVisible({ timeout: 15_000 });
      await expect(dryRunCard).toContainText(/Prêt pour exécution/i);
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "tier1-dry-run-valid",
        "Palier 1 (2 étapes) — simulation Dry-Run validée avant exécution",
      );

      // 3. Validation, publication et exécution complète
      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      const validateBtn = page.getByRole("button", { name: "Valider brouillon" });
      await expect(validateBtn).toBeEnabled({ timeout: 10_000 });
      await validateBtn.click();
      await expect(page.getByTestId("workflow-validation-report")).toContainText(/Valide/i, {
        timeout: 15_000,
      });

      await page.getByRole("button", { name: "Continuer vers la publication" }).click();
      const publishBtn = page.getByRole("button", { name: "Publier version" });
      await expect(publishBtn).toBeEnabled({ timeout: 10_000 });
      await publishBtn.click();

      const viewRunsBtn = page.getByRole("button", { name: "Voir les exécutions" });
      await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
      await viewRunsBtn.click();

      const prepSummary = page
        .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
        .first();
      await expect(prepSummary).toBeVisible({ timeout: 15_000 });
      await prepSummary.click();

      const versionField = page.getByRole("combobox", { name: "Version publiée" });
      await expect(versionField).toBeVisible({ timeout: 10_000 });
      await versionField.click();
      await versionField.fill("palier1");
      const wfOpt = page.getByRole("option", { name: /palier1|debutant/i }).first();
      await expect(wfOpt).toBeVisible({ timeout: 10_000 });
      await wfOpt.click();
      await versionField.press("Escape");

      // Lorsque plusieurs missions existent (ex. après Demo 05 / Demo 09), sélectionner une mission disposant d'un périmètre repris
      const missionField = page.getByRole("combobox", { name: "Mission" });
      await expect(missionField).toBeVisible({ timeout: 10_000 });
      const prepForm = page.locator(".workflow-run-preparation");
      if (
        !(await prepForm
          .getByText("Périmètre de la mission repris")
          .isVisible()
          .catch(() => false))
      ) {
        await missionField
          .locator("..")
          .getByRole("button", { name: /Afficher les choix/i })
          .click();
        await expect(page.getByRole("option").first()).toBeVisible({ timeout: 10_000 });
        const optionCount = await page.getByRole("option").count();
        for (let idx = 0; idx < optionCount; idx += 1) {
          if (idx > 0) {
            await missionField
              .locator("..")
              .getByRole("button", { name: /Afficher les choix/i })
              .click();
            await expect(page.getByRole("option").nth(idx)).toBeVisible({ timeout: 10_000 });
          }
          await page.getByRole("option").nth(idx).click();
          await missionField.press("Escape");
          const hasScope = await prepForm
            .getByText("Périmètre de la mission repris")
            .waitFor({ state: "visible", timeout: 4_000 })
            .then(() => true)
            .catch(() => false);
          if (hasScope) break;
        }
      }

      const prepareRunBtn = page.getByRole("button", { name: "Préparer l’exécution" });
      await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
      await prepareRunBtn.click();

      const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
      await expect(consultBtn).toBeVisible({ timeout: 20_000 });
      await consultBtn.click();

      const startBtn = page
        .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
        .first();
      await expect(startBtn).toBeEnabled({ timeout: 15_000 });
      await startBtn.click();

      const flowChart = page.getByTestId("workflow-run-flow-chart");
      await expect(flowChart).toBeVisible({ timeout: 15_000 });
      await expect
        .poll(
          async () => {
            const statuses = await flowChart
              .locator(".ui-flow-step")
              .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")));
            return statuses.join(",");
          },
          { timeout: 35_000 },
        )
        .toBe("done,done,done");
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "tier1-run-succeeded",
        "Palier 1 — exécution déterministe terminée à 100 %",
      );

      // 4. Question rapide dans le Chat avec le vrai LLM OpenAI gpt-4o-mini
      await demo.goToSpace("chat");
      const quickTrigger = page.getByTestId("chat-quick-model-trigger");
      await expect(quickTrigger).toBeVisible({ timeout: 10_000 });
      await quickTrigger.click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      await modelDialog.getByTestId(`model-combobox-option-${manifest.openaiModel}`).click();
      await expect(quickTrigger).toContainText(manifest.openaiModel, { timeout: 10_000 });

      const composer = page.getByTestId("chat-composer-input");
      await composer.fill(
        "En 2 points brefs, quel gain apporte un Dry-Run avant d'exécuter un workflow FinOps ?",
      );
      await expect(page.getByTestId("chat-composer-send")).toBeEnabled({ timeout: 10_000 });
      await page.getByTestId("chat-composer-send").click();

      const assistantReplies = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantReplies.last()).toBeVisible({
        timeout: 65_000,
      });
      await expect(assistantReplies.last()).toContainText(/\S{20,}/, {
        timeout: 65_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "tier1-live-chat-openai",
        `Palier 1 — question rapide traitée en direct par ${manifest.openaiModel}`,
      );
    } finally {
      await demo.finalize(context, {
        title: "Palier 1 — Prise en main simple (2 étapes, Dry-Run & Chat OpenAI)",
        promise:
          "Démarrer en moins de deux minutes : charger le preset Débutant en 1 clic, vérifier via Dry-Run, exécuter à 100 % et interroger gpt-4o-mini en direct.",
        deploymentMode: "Binaire hôte unifié (auth_mode=none)",
        authProfile: "none",
        modelsUsed: [manifest.openaiModel],
        specFile: "apps/gui-renderer/e2e/demos/level-1-simple-prise-en-main.spec.ts",
      });
    }
  });
});
