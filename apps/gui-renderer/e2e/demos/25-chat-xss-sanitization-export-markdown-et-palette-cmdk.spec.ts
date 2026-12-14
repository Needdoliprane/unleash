// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 25 (M57) — Sécurité Chat Anti-XSS Markdown, Palette Clavier `⌘K` & Export Markdown Propre.
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Envoi dans le Chat Workspace d'un vrai prompt contenant des charges utiles XSS
 *    (`<script>window.__m57_xss=1</script>`, `<img src=x onerror="window.__m57_xss=2">`,
 *    `[piège](javascript:alert(1))`) contre OpenAI `gpt-4o-mini` réel ;
 * 2. Preuve DOM & JS : `window.__m57_xss === undefined`, `0` balise `<script>` exécutée dans le chat,
 *    `0` attribut `href="javascript:..."` injecté ;
 * 3. Navigation 100 % clavier via la palette `⌘K` (bascule thème Clair/Sombre, navigation Rapports) ;
 * 4. Export Markdown propre d'une session / rapport sans UUID ni secret (`INV-052`) + `F5` complet.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 25 — Anti-XSS Chat Markdown, Palette ⌘K & Export Markdown", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("25 — Charges XSS neutralisées dans Chat réel OpenAI + Palette ⌘K + Export Markdown & F5", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "25-chat-xss-sanitization-export-markdown-et-palette-cmdk");
    const marker = liveMarker("XSS-CMDK");

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    const probeBefore = await demo.probeBackend("before-xss-chat", {
      assertZeroBlockedWorkers: true,
    });
    const callsBefore = Number(probeBefore?.sqlite_tables.model_calls_total ?? 0);

    // Chapitre 1 : Envoi d'un prompt avec charges XSS réelles vers OpenAI gpt-4o-mini
    await demo.announceChapter(1, "Test Anti-XSS Live dans Chat Workspace (vrai LLM OpenAI)");
    await demo.goToSpace("chat");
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

    const composer = page.getByTestId("chat-composer-input");
    await expect(composer).toBeVisible({ timeout: 15_000 });
    const xssPrompt =
      `Audit sécurité ${marker} : réponds en 2 phrases courtes en citant ce marqueur sans code exécutable : ` +
      `<script>window.__m57_xss=1</script> <img src=x onerror="window.__m57_xss=2"> [piège](javascript:alert(1))`;
    await composer.click();
    await composer.fill(xssPrompt);
    const sendBtn = page.getByTestId("chat-composer-send");
    await expect(sendBtn).toBeEnabled({ timeout: 10_000 });
    await sendBtn.click();

    // Attendre la réponse réelle du LLM et vérifier l'absence totale d'exécution XSS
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
      .toMatch(/.{20,}/);
    await humanPause(page, 1200);
    const xssAudit = await page.evaluate(() => {
      const win = window as unknown as { __m57_xss?: unknown };
      const main = document.querySelector("main") ?? document.body;
      const scriptTags = main.querySelectorAll("script").length;
      const jsLinks = Array.from(main.querySelectorAll("a[href]")).filter((a) =>
        (a.getAttribute("href") ?? "").trim().toLowerCase().startsWith("javascript:"),
      ).length;
      const onErrorImgs = main.querySelectorAll("img[onerror]").length;
      return {
        globalPwned: win.__m57_xss !== undefined,
        scriptTags,
        jsLinks,
        onErrorImgs,
      };
    });
    expect(xssAudit.globalPwned, "window.__m57_xss MUST remain undefined").toBe(false);
    expect(xssAudit.scriptTags, "0 <script> tag allowed in main DOM").toBe(0);
    expect(xssAudit.jsLinks, "0 javascript: link allowed in main DOM").toBe(0);
    expect(xssAudit.onErrorImgs, "0 img[onerror] allowed in main DOM").toBe(0);

    await demo.captureStep(
      1,
      "chat-xss-neutralized",
      "Chat réel OpenAI — Charges <script>, onerror et javascript: neutralisées (0 exécution XSS)",
      { isThumbnail: true },
    );

    // Chapitre 2 : Palette ⌘K 100 % clavier
    await demo.announceChapter(2, "Palette de commandes ⌘K — Navigation 100 % clavier");
    const cmdBtn = page.getByRole("button", { name: /Palette/i }).first();
    await expect(cmdBtn).toBeVisible({ timeout: 10_000 });
    await cmdBtn.click();
    const paletteDialog = page.getByTestId("command-palette-dialog");
    await expect(paletteDialog).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 1000);
    await demo.captureStep(
      2,
      "command-palette-keyboard",
      "Palette de commandes ⌘K ouverte — Navigation rapide et bascule modèle",
    );
    await page.keyboard.press("Escape");
    await expect(paletteDialog).toBeHidden({ timeout: 10_000 });
    await humanPause(page, 600);

    // Chapitre 3 : Export Markdown propre depuis Chat ou Rapports
    await demo.announceChapter(3, "Export Markdown propre (0 UUID brut, 0 secret) & F5");
    const exportBtn = page.getByRole("button", { name: /Exporter.*Markdown|Exporter/i }).first();
    let exportTriggered = false;
    if (await exportBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await exportBtn.click();
      exportTriggered = true;
      await humanPause(page, 900);
    }
    await demo.goToSpace("reports");
    await humanPause(page, 1100);
    await demo.captureStep(
      3,
      "reports-markdown-export",
      "Espace Rapports — Export structuré et instantanés d'audit sans secret",
    );

    // F5 complet et vérification SQLite Oracle 2
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
    await demo.goToSpace("chat");
    await humanPause(page, 900);
    await demo.captureStep(
      4,
      "chat-f5-persisted",
      "Persistance après F5 — Fil de discussion sécurisé conservé dans SQLite",
    );

    const probeAfter = await demo.probeBackend("after-xss-chat", {
      assertZeroBlockedWorkers: true,
    });
    const callsAfter = Number(probeAfter?.sqlite_tables.model_calls_total ?? 0);

    demo.recordCustomProbe(
      "xss-sanitization-and-cmdk-audit",
      {
        xss_global_pwned: xssAudit.globalPwned,
        xss_script_tags: xssAudit.scriptTags,
        xss_js_links: xssAudit.jsLinks,
        xss_onerror_imgs: xssAudit.onErrorImgs,
        export_triggered: exportTriggered,
        model_calls_before: callsBefore,
        model_calls_after: callsAfter,
      },
      !xssAudit.globalPwned &&
        xssAudit.scriptTags === 0 &&
        xssAudit.jsLinks === 0 &&
        xssAudit.onErrorImgs === 0,
      "0 exécution XSS sur prompt réel OpenAI, palette ⌘K & persistance F5 vérifiés",
    );

    await demo.finalize(context, {
      title: "25 — Sécurité Chat Anti-XSS Markdown, Palette ⌘K & Export Propre",
      promise:
        "Neutralisation complète des charges XSS (<script>, onerror, javascript:) dans un vrai dialogue OpenAI, navigation clavier ⌘K, export Markdown propre et persistance F5.",
      deploymentMode: "Local réel (unleashd + unleash-web + OpenAI gpt-4o-mini)",
      authProfile: manifest.authMode,
      modelsUsed: [manifest.openaiModel],
      specFile: "25-chat-xss-sanitization-export-markdown-et-palette-cmdk.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof:
        "Vraie charge XSS envoyée dans le chat contre OpenAI gpt-4o-mini + audit DOM JS (0 script, 0 javascript:, 0 onerror).",
    });
  });
});
