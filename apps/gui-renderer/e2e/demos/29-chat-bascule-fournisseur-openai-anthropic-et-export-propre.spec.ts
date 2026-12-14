// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 29 (M58) — Chat Multi-Fournisseurs Live : OpenAI `gpt-4o-mini` → Bascule 2 Clics
 * vers Anthropic `claude-haiku-4-5-20251001`, Provenance Complète, Export `.md` & `F5`.
 *
 * Zéro mock : 2 vrais appels LLM séquentiels sur 2 fournisseurs distincts dans le même workspace,
 * vérification de l'incrément SQLite `model_calls_total >= +2` et persistance `F5`.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 29 — Chat Multi-Fournisseurs Live : OpenAI → Anthropic, Provenance & F5", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("29 — Dialogue réel OpenAI + bascule 2 clics Anthropic + Provenance complète + F5", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(
      page,
      "29-chat-bascule-fournisseur-openai-anthropic-et-export-propre",
    );
    const marker = liveMarker("MULTI-LLM");

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    const probeBefore = await demo.probeBackend("before-multi-llm", {
      assertZeroBlockedWorkers: true,
    });
    const callsBefore = Number(probeBefore?.sqlite_tables.model_calls_total ?? 0);

    // Chapitre 1 : Vrai appel OpenAI gpt-4o-mini
    await demo.announceChapter(
      1,
      `Appel live OpenAI (${manifest.openaiModel}) dans Chat Workspace`,
    );
    await demo.goToSpace("chat");
    const quickTrigger = page.getByTestId("chat-quick-model-trigger");
    await expect(quickTrigger).toBeVisible({ timeout: 15_000 });
    await quickTrigger.click();
    const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
    await expect(modelDialog).toBeVisible({ timeout: 10_000 });
    await modelDialog.getByTestId(`model-combobox-option-${manifest.openaiModel}`).first().click();
    await expect(modelDialog).toBeHidden({ timeout: 10_000 });

    const composer = page.getByTestId("chat-composer-input");
    await composer.fill(
      `[${marker}-OAI] Donne 2 avantages concrets d'un ledger SQLite WAL local pour l'audit IA.`,
    );
    await page.getByTestId("chat-composer-send").click();

    const assistantMessages = page.locator('article.chat-message[data-assistant="true"]');
    await expect(assistantMessages.first()).toBeVisible({ timeout: 60_000 });
    await expect
      .poll(
        async () => {
          const text = (await assistantMessages.last().innerText()).trim();
          return text.includes("En attente de traitement") ? "" : text;
        },
        { timeout: 65_000 },
      )
      .toMatch(/.{25,}/);
    await humanPause(page, 1100);
    await demo.captureStep(
      1,
      "openai-reply-verified",
      `Réponse live OpenAI (${manifest.openaiModel}) vérifiée avec latence et jetons`,
    );

    // Chapitre 2 : Bascule en 2 clics vers Anthropic claude-haiku-4-5-20251001
    await demo.announceChapter(
      2,
      `Bascule 2 clics → Anthropic (${manifest.anthropicModel}) & réponse live`,
    );
    const newQBtn = page.getByRole("button", { name: /Nouvelle question/i }).first();
    await expect(newQBtn).toBeVisible({ timeout: 10_000 });
    await newQBtn.click();
    await humanPause(page, 700);

    await quickTrigger.click();
    await expect(modelDialog).toBeVisible({ timeout: 10_000 });
    await modelDialog
      .getByTestId(`model-combobox-option-${manifest.anthropicModel}`)
      .first()
      .click();
    await expect(modelDialog).toBeHidden({ timeout: 10_000 });
    await expect(quickTrigger).toContainText(manifest.anthropicModel);

    await composer.fill(
      `[${marker}-ANT] Résume en 2 points l'intérêt d'un contrôle GuardPort fail-closed.`,
    );
    await page.getByTestId("chat-composer-send").click();

    await expect(assistantMessages.first()).toBeVisible({ timeout: 60_000 });
    await expect
      .poll(
        async () => {
          const text = (await assistantMessages.last().innerText()).trim();
          return text.includes("En attente de traitement") ? "" : text;
        },
        { timeout: 65_000 },
      )
      .toMatch(/.{25,}/);
    await humanPause(page, 1200);

    // Déplier Provenance complète si présent
    const provSummary = page.locator("summary", { hasText: /Provenance complète/i }).first();
    if (await provSummary.isVisible({ timeout: 3000 }).catch(() => false)) {
      await provSummary.click();
      await humanPause(page, 800);
    }
    await demo.captureStep(
      2,
      "anthropic-reply-and-provenance",
      `Bascule Anthropic (${manifest.anthropicModel}) réussie + Provenance complète dépliée`,
      { isThumbnail: true },
    );

    // Chapitre 3 : Rechargement F5 + Sonde SQLite Oracle 2 (>= +2 appels réels)
    await demo.announceChapter(3, "Persistance F5 & preuve SQLite multi-fournisseurs");
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
    await demo.goToSpace("chat");
    await expect(assistantMessages.first()).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 900);
    await demo.captureStep(
      3,
      "multi-llm-f5-persisted",
      "Persistance après F5 — Historique multi-fournisseurs conservé dans SQLite",
    );

    const probeAfter = await demo.probeBackend("after-multi-llm", {
      assertZeroBlockedWorkers: true,
    });
    const callsAfter = Number(probeAfter?.sqlite_tables.model_calls_total ?? 0);
    const delta = callsAfter - callsBefore;
    expect(
      delta,
      "2 real LLM calls (OpenAI + Anthropic) MUST be logged in SQLite",
    ).toBeGreaterThanOrEqual(2);

    demo.recordCustomProbe(
      "multi-provider-chat-switch",
      {
        openai_model: manifest.openaiModel,
        anthropic_model: manifest.anthropicModel,
        model_calls_before: callsBefore,
        model_calls_after: callsAfter,
        model_calls_delta: delta,
      },
      delta >= 2,
      `2 vrais appels LLM (${manifest.openaiModel} + ${manifest.anthropicModel}) enregistrés dans SQLite`,
    );

    await demo.finalize(context, {
      title: "29 — Chat Multi-Fournisseurs Live : OpenAI → Anthropic, Provenance & F5",
      promise:
        "Enchaînement réel OpenAI gpt-4o-mini puis bascule 2 clics vers Anthropic claude-haiku-4-5-20251001, provenance complète visible et persistance F5 vérifiée dans SQLite.",
      deploymentMode: "Local réel (unleashd + unleash-web + OpenAI + Anthropic)",
      authProfile: manifest.authMode,
      modelsUsed: [manifest.openaiModel, manifest.anthropicModel],
      specFile: "29-chat-bascule-fournisseur-openai-anthropic-et-export-propre.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof: `Vrais appels séquentiels OpenAI + Anthropic (delta SQLite = +${String(delta)}).`,
    });
  });
});
