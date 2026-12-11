// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 01 — Chat Workspace & Vrais LLMs", () => {
  test("streaming SSE OpenAI + switch Anthropic + persistance F5 + coûts", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "01-chat-workspace-real-llm");
    // ChatModelPicker sonde GetProviderProfile sur le scope projet avant repli personnel sur F5 (NotFoundOrHidden 404 attendu).
    demo.allowHttpError({ status: 404, urlPattern: /\/api\/v1\/query\/GetProviderProfile/ });
    demo.allowConsoleError(/Failed to load resource:.*404 \(Not Found\)/);
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("chat");

    const chatPanel = page.locator("#space-panel-chat");
    const composer = chatPanel.locator("textarea").first();
    await expect(composer).toBeVisible({ timeout: 15_000 });

    const modelTrigger = chatPanel.getByTestId("chat-quick-model-trigger");
    await expect(modelTrigger).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(1, "chat-accueil", "Chat ouvert pré-connecté avec profil OpenAI");

    await modelTrigger.click();
    await humanPause(page, 900);
    const oaiOption = page
      .locator(
        '[data-testid^="model-combobox-option-gpt-4o-mini"], [data-testid^="model-combobox-option-"]',
      )
      .filter({ hasText: /gpt-4o-mini/i })
      .first();
    if (await oaiOption.isVisible().catch(() => false)) {
      await oaiOption.click();
      await humanPause(page, 800);
    } else {
      await page.keyboard.press("Escape");
    }

    const promptOpenAi =
      "Explique en deux phrases brèves comment le routage local-first d'Unleash optimise les coûts FinOps.";
    await composer.fill(promptOpenAi);
    await humanPause(page, 1200);
    await demo.captureStep(2, "prompt-openai", "Prompt saisi vers OpenAI gpt-4o-mini");

    await chatPanel.locator('button[type="submit"]').first().click();

    const transcript = chatPanel.locator(".chat-transcript");
    await expect(transcript).toContainText(promptOpenAi, { timeout: 20_000 });
    await expect(async () => {
      const count = await transcript.locator("> *").count();
      expect(count).toBeGreaterThanOrEqual(2);
      const lastText = (await transcript.locator("> *").last().innerText()).trim();
      expect(lastText.length).toBeGreaterThan(30);
    }).toPass({ timeout: 45_000 });

    await humanPause(page, 1800);
    await demo.captureStep(
      3,
      "reponse-openai-live",
      "Réponse streaming réelle reçue depuis OpenAI",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await demo.goToSpace("chat");
    await expect(chatPanel.locator("textarea").first()).toBeVisible({ timeout: 15_000 });
    await expect(chatPanel.locator(".chat-transcript")).toContainText(promptOpenAi, {
      timeout: 15_000,
    });
    await humanPause(page, 1400);
    await demo.captureStep(
      4,
      "persistance-f5",
      "Persistance SQLite confirmée après rechargement F5",
    );

    const newConvBtn = chatPanel.getByRole("button", { name: /Nouvelle question/i }).first();
    if (await newConvBtn.isVisible().catch(() => false)) {
      await newConvBtn.click();
      await humanPause(page, 900);
    }

    await modelTrigger.click();
    await humanPause(page, 1000);
    const antOption = page.locator('[data-testid^="model-combobox-option-claude-haiku"]').first();
    await expect(antOption).toBeVisible({ timeout: 10_000 });
    await demo.captureStep(5, "switch-anthropic", "Bascule dynamique vers Anthropic claude-haiku");
    await antOption.click();
    await humanPause(page, 900);

    const promptAnthropic =
      "Cite deux garanties concrètes apportées par ActionBroker et GuardPort sur un orchestrateur.";
    await composer.fill(promptAnthropic);
    await humanPause(page, 1100);
    await chatPanel.locator('button[type="submit"]').first().click();

    await expect(transcript).toContainText(promptAnthropic, { timeout: 20_000 });
    await expect(async () => {
      const count = await transcript.locator("> *").count();
      expect(count).toBeGreaterThanOrEqual(2);
      const lastText = (await transcript.locator("> *").last().innerText()).trim();
      expect(lastText.length).toBeGreaterThan(30);
    }).toPass({ timeout: 45_000 });

    await humanPause(page, 1800);
    await demo.captureStep(
      6,
      "reponse-anthropic-live",
      "Réponse réelle reçue depuis Anthropic Claude Haiku",
    );

    await demo.goToSpace("settings");
    const settingsPanel = page.locator("#space-panel-settings");
    const budgetTab = settingsPanel
      .locator('button, [role="tab"]')
      .filter({ hasText: /Budget/i })
      .first();
    if (await budgetTab.isVisible().catch(() => false)) {
      await budgetTab.click();
      await humanPause(page, 1500);
    }
    await expect(settingsPanel).toContainText(/Budget|Coût/i, { timeout: 10_000 });
    await demo.captureStep(7, "budget-et-couts", "Vue Budget et compteurs d'enveloppes de coûts");

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "01 — Chat Workspace & Vrais LLMs",
      promise:
        "Conversation SSE multi-fournisseurs réelle (OpenAI gpt-4o-mini puis switch Anthropic claude-haiku-4-5-20251001), persistance après F5, et suivi des budgets.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none loopback)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: [manifest.openaiModel, manifest.anthropicModel],
      specFile: "apps/gui-renderer/e2e/demos/01-chat-workspace-real-llm.spec.ts",
    });
  });
});
