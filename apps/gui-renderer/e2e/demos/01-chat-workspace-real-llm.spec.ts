// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 01 — Chat Workspace & Vrais LLMs (OpenAI + Anthropic)", () => {
  test("dialogue streaming SSE OpenAI gpt-4o-mini, persistance F5, switch Anthropic claude-haiku-4-5 et vue budget", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("CHAT");
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-01`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "01-chat-workspace-real-llm");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("chat");
      await demo.captureStep(1, "chat-workspace-initial", "Chat Workspace pré-authentifié prêt");

      // 1. Sélection du profil OpenAI (gpt-4o-mini) dans la barre rapide
      const quickTrigger = page.getByTestId("chat-quick-model-trigger");
      await expect(quickTrigger).toBeVisible({ timeout: 15_000 });
      await quickTrigger.click();

      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });

      const openaiOption = modelDialog
        .getByTestId(`model-combobox-option-${manifest.openaiModel}`)
        .first();
      await expect(openaiOption).toBeVisible({ timeout: 10_000 });
      await openaiOption.click();
      await expect(modelDialog).toBeHidden({ timeout: 10_000 });
      await expect(quickTrigger).toContainText(manifest.openaiModel);
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "openai-model-selected",
        `Modèle OpenAI sélectionné (${manifest.openaiModel})`,
      );

      // 2. Envoi d'une vraie question FinOps via SSE vers OpenAI
      const composer = page.getByTestId("chat-composer-input");
      await expect(composer).toBeVisible({ timeout: 10_000 });
      await composer.click();
      await composer.fill(
        `[${marker}] Présente en 3 points concis comment maîtriser le coût et la souveraineté d'un workflow IA multi-fournisseurs.`,
      );
      await humanPause(page, 1200);
      await demo.captureStep(3, "prompt-openai-ready", "Question FinOps saisie avant envoi");

      await expect(page.getByTestId("chat-composer-send")).toBeEnabled({ timeout: 10_000 });
      await page.getByTestId("chat-composer-send").click();

      // Attente de la réponse SSE OpenAI réelle
      const assistantMessages = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantMessages.first()).toBeVisible({ timeout: 60_000 });
      await expect
        .poll(
          async () => {
            const count = await assistantMessages.count();
            if (count === 0) return "";
            const text = (await assistantMessages.nth(count - 1).innerText()).trim();
            if (text.includes("En attente de traitement")) return "";
            return text;
          },
          { timeout: 65_000 },
        )
        .toMatch(/.{25,}/);
      const openaiReplyText = (await assistantMessages.first().innerText()).trim();
      expect(openaiReplyText.length).toBeGreaterThan(25);
      await humanPause(page, 1600);
      await demo.captureStep(
        4,
        "openai-sse-response",
        `Réponse streaming OpenAI (${manifest.openaiModel}) vérifiée`,
      );

      // 3. Rechargement complet F5 pour vérifier la persistance SQLite durable
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("chat");
      await expect(assistantMessages.first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "persisted-after-f5",
        "Persistance de la conversation vérifiée après F5",
      );

      // 4. Nouvelle conversation -> Switch vers Anthropic (claude-haiku-4-5-20251001) + réponse réelle
      const newQuestionBtn = page.getByRole("button", { name: /Nouvelle question/i }).first();
      await expect(newQuestionBtn).toBeVisible({ timeout: 10_000 });
      await newQuestionBtn.click();
      await humanPause(page, 800);

      await expect(quickTrigger).toBeVisible({ timeout: 10_000 });
      await quickTrigger.click();
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });

      const anthropicOption = modelDialog
        .getByTestId(`model-combobox-option-${manifest.anthropicModel}`)
        .first();
      await expect(anthropicOption).toBeVisible({ timeout: 10_000 });
      await anthropicOption.click();
      await expect(modelDialog).toBeHidden({ timeout: 10_000 });
      await expect(quickTrigger).toContainText(manifest.anthropicModel);

      await composer.click();
      await composer.fill(
        "Cite en 2 puces pourquoi un workflow déterministe sépare observation et décision.",
      );
      await page.getByTestId("chat-composer-send").click();

      await expect
        .poll(
          async () => {
            const count = await assistantMessages.count();
            if (count === 0) return "";
            const text = (await assistantMessages.nth(count - 1).innerText()).trim();
            if (text.includes("En attente de traitement")) return "";
            return text;
          },
          { timeout: 65_000 },
        )
        .toMatch(/.{20,}/);
      await humanPause(page, 1500);
      await demo.captureStep(
        6,
        "anthropic-switch-response",
        `Bascule sur Anthropic (${manifest.anthropicModel}) et réponse réelle reçue`,
      );

      // 5. Vue Budget & graphiques analytiques dans Paramètres
      await demo.goToSpace("settings");
      const budgetTab = page.getByRole("tab", { name: /Budgets/i }).first();
      await expect(budgetTab).toBeVisible({ timeout: 10_000 });
      await budgetTab.click();
      const budgetChart = page.getByTestId("budget-allocation-chart");
      await expect(budgetChart).toBeVisible({ timeout: 15_000 });
      await expect(budgetChart.locator("svg").first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        7,
        "budget-analytics-chart",
        "Vue Budgets, politique active et graphiques Recharts",
      );

      await demo.finalize(context, {
        title: "01 — Chat Workspace & Vrais LLMs (OpenAI + Anthropic)",
        promise:
          "Dialogue interactif streaming SSE multi-fournisseurs (OpenAI puis Anthropic), persistance durable F5 et suivi budgétaire en temps réel sans aucune clé API exposée.",
        deploymentMode: "Local natif (unleashd + unleash-web, loop loopback auth_mode=none)",
        authProfile: "Pré-authentifié dès l'image 1 (coffre secret natif côté daemon)",
        modelsUsed: [manifest.openaiModel, manifest.anthropicModel],
        specFile: "01-chat-workspace-real-llm.spec.ts",
        liveRunMarker: marker,
        antiMockProof: `Appels API réels OpenAI (${manifest.openaiModel}) et Anthropic (${manifest.anthropicModel}) via unleashd + rechargement complet F5 confirmant la lecture SQLite (${marker}).`,
      });
    } finally {
      await context.close();
    }
  });
});
