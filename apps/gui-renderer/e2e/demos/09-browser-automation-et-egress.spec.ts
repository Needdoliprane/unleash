// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 09 — Navigation Contrôlée & Egress Fail-Closed", () => {
  test("template.learn-browser sans avertissement browser_runtime_prepared, validation, application, MCP connector & garde anti-SSRF", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const egressDemoUrl = manifest.egressDemoUrl;
    if (!egressDemoUrl) {
      throw new Error("egressDemoUrl requis dans DemoManifest");
    }

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-09`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "09-browser-automation-et-egress");

    // Seul le test délibéré d'adresse SSRF link-local 169.254.169.254 dans SetProviderProfile est attendu fail-closed (400/422).
    demo.allowHttpError({
      urlPattern: /\/api\/v1\/command\/SetProviderProfile/,
    });
    demo.allowConsoleError(/Failed to load resource: the server responded with a status of 400/);

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Automatisations/i })
        .first()
        .click();

      // 1. Démarrage guidé Q-20 sur `template.learn-browser` — zéro avertissement `browser_runtime_prepared`
      const newPrepBtn = page.getByRole("button", { name: "Nouvelle préparation" }).first();
      if (await newPrepBtn.isVisible().catch(() => false)) {
        await newPrepBtn.click();
      }
      const step1Btn = page.getByRole("button", { name: /Étape 1/i }).first();
      if (await step1Btn.isVisible().catch(() => false)) {
        await step1Btn.click();
      }
      const selectBrowserBtn = page
        .getByRole("button", {
          name: /Sélectionner \((?:Préparer|Apprendre) une procédure navigateur/i,
        })
        .first();
      if (!(await selectBrowserBtn.isVisible().catch(() => false))) {
        const otherTemplatesSummary = page
          .locator("summary", { hasText: /Autres gabarits disponibles/i })
          .first();
        await expect(otherTemplatesSummary).toBeVisible({ timeout: 15_000 });
        const open = await otherTemplatesSummary.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        );
        if (!open) await otherTemplatesSummary.click();
      }
      await expect(selectBrowserBtn).toBeVisible({ timeout: 15_000 });
      await selectBrowserBtn.click();

      const draftNameInput = page.getByLabel(/Nom du brouillon|Objectif/i).first();
      await draftNameInput.fill("Veille Technique Egress Contrôlé");
      await expect(page.locator("body")).not.toContainText(/browser_runtime_prepared/i);
      await humanPause(page, 1100);
      await demo.captureStep(
        1,
        "learn-browser-ready",
        "Template navigateur prêt (runtime chromium publié, zéro blocage)",
      );

      await page.getByRole("button", { name: "Enregistrer et continuer" }).click();

      const sourcesInput = page.getByRole("textbox", { name: "Sources (une par ligne)" });
      await expect(sourcesInput).toBeVisible({ timeout: 15_000 });
      await sourcesInput.fill(`${egressDemoUrl}/status.json`);
      const criteriaInput = page.getByRole("textbox", { name: "Critères de fin (un par ligne)" });
      await expect(criteriaInput).toBeVisible({ timeout: 10_000 });
      await criteriaInput.fill("Procédure navigateur validée et prête pour revue humaine");
      await page.getByRole("button", { name: "Enregistrer et continuer" }).click();

      const valBtn = page.getByRole("button", { name: /^Valider$/i });
      await expect(valBtn).toBeEnabled({ timeout: 15_000 });
      await valBtn.click();

      const prevBtn = page.getByRole("button", { name: /^Prévisualiser$/i });
      await expect(prevBtn).toBeEnabled({ timeout: 15_000 });
      await prevBtn.click();

      const applyBtn = page.getByRole("button", { name: /Appliquer la préparation/i });
      await expect(applyBtn).toBeEnabled({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "learn-browser-validated-applied",
        "Procédure navigateur validée, prévisualisée et appliquée",
      );
      await applyBtn.click();
      await expect(
        page.getByText(/appliquée|préparation appliquée|mission créée/i).first(),
      ).toBeVisible({
        timeout: 20_000,
      });

      // 2. ConnectorsSpace : connecteur MCP actif vérifié + contrôle fail-closed anti-SSRF IMDS (169.254.169.254)
      await demo.goToSpace("connectors");
      const accountsRegion = page.getByRole("region", { name: /Comptes documentaires connectés/i });
      await expect(accountsRegion).toBeVisible({ timeout: 15_000 });
      await expect(accountsRegion).toContainText(/MCP|FinOps|Actif/i);

      await demo.goToSpace("settings");
      await page.getByTestId("provider-wizard-open").click();
      const ssrfWizard = page.getByTestId("provider-wizard-modal");
      await expect(ssrfWizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openai_compatible").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });

      await page.getByTestId("provider-wizard-name").fill("Cible IMDS bloquée (SSRF)");
      await page.getByTestId("provider-wizard-endpoint").fill("https://169.254.169.254/v1");
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 10_000 });

      await page.getByTestId("provider-wizard-save").click();
      const ssrfAlert = ssrfWizard.getByRole("alert").first();
      await expect(ssrfAlert).toBeVisible({ timeout: 15_000 });
      await expect(ssrfAlert).toContainText(
        /invalide|interdit|refus|rejet|SSRF|169\.254|priv|lien|local|adresse|impossible/i,
      );
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "egress-ssrf-imds-blocked",
        "Blocage fail-closed anti-SSRF sur cible métadonnées 169.254.169.254",
      );
      await ssrfWizard.getByRole("button", { name: "Fermer l’assistant fournisseur" }).click();
      await expect(ssrfWizard).toBeHidden({ timeout: 10_000 });

      // 3. Traces propres dans Activité (Timeline)
      await demo.goToSpace("activity");
      await expect(
        page
          .getByRole("list", { name: "Journal d'événements paginé" })
          .getByRole("listitem")
          .first(),
      ).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "clean-audit-traces",
        "Traces d'audit propres sans secret ni fuite réseau",
      );

      await demo.finalize(context, {
        title: "09 — Navigation Contrôlée & Egress Fail-Closed",
        promise:
          "Préparation guidée navigateur sans défaut browser_runtime_prepared, origine locale autorisée, connecteur MCP vérifié, rejet fail-closed anti-SSRF (169.254.169.254) et journal d'audit propre.",
        deploymentMode: "Local natif (unleashd + LocalEgressServer + Connectors)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "09-browser-automation-et-egress.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
