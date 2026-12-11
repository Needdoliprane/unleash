// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 09 — Navigation Contrôlée & Egress Fail-Closed", () => {
  test("automatisation navigateur F019, egress autorisé vs SSRF/hors-allowlist bloqué fail-closed", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "09-browser-automation-et-egress");
    demo.allowHttpError({ status: 400, urlPattern: /\/api\/v1\/command\// });
    demo.allowHttpError({ status: 422, urlPattern: /\/api\/v1\/command\// });
    demo.allowHttpError({ status: 403, urlPattern: /\/api\/v1\/command\// });
    demo.allowConsoleError(/400|422|403|ssrf|169\.254/i);
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("workflows");

    const autoPanel = page.locator("#space-panel-workflows");
    await expect(autoPanel).toBeVisible({ timeout: 15_000 });
    await autoPanel
      .getByRole("button", { name: /^Automatisations$/i })
      .first()
      .click();
    await expect(autoPanel.getByTestId("q20-guide-heading")).toBeVisible({ timeout: 15_000 });

    const otherTpl = autoPanel.getByTestId("q20-other-templates");
    if (await otherTpl.isVisible().catch(() => false)) {
      await otherTpl.locator("summary").click();
      await humanPause(page, 900);
    }
    const browserTpl = autoPanel.getByRole("button", { name: /procédure navigateur/i }).first();
    await expect(browserTpl).toBeVisible({ timeout: 10_000 });
    await browserTpl.click();
    await humanPause(page, 900);

    const step1Next = autoPanel.getByRole("button", { name: /Enregistrer et continuer/i }).first();
    await expect(step1Next).toBeEnabled({ timeout: 10_000 });
    await step1Next.click();
    await humanPause(page, 1000);

    const allowedUrl = `${manifest.egressDemoUrl ?? "http://127.0.0.1:8080"}/docs/architecture`;
    const sourcesBox = autoPanel.getByRole("textbox", { name: "Sources (une par ligne)" });
    await expect(sourcesBox).toBeVisible({ timeout: 10_000 });
    await sourcesBox.fill(allowedUrl);
    const criteriaBox = autoPanel.getByRole("textbox", { name: "Critères de fin (un par ligne)" });
    if (await criteriaBox.isVisible().catch(() => false)) {
      await criteriaBox.fill("Extraction conforme sans fuite ni redirection non autorisée");
    }
    await humanPause(page, 1100);
    await demo.captureStep(
      1,
      "browser-egress-autorise",
      "Procédure navigateur F019 pointant vers un domaine local explicitement autorisé",
    );

    const saveDraft = autoPanel.getByRole("button", { name: /Enregistrer et continuer/i }).first();
    await expect(saveDraft).toBeEnabled({ timeout: 10_000 });
    await saveDraft.click();
    await humanPause(page, 1100);

    const validateBtn = autoPanel.getByRole("button", { name: /^Valider$/i }).first();
    await expect(validateBtn).toBeEnabled({ timeout: 10_000 });
    await validateBtn.click();
    await humanPause(page, 1300);
    await demo.captureStep(
      2,
      "apercu-navigation-autorisee",
      "Validation F019 et aperçu des sources autorisées avant exécution",
    );

    await demo.goToSpace("settings");
    const settingsPanel = page.locator("#space-panel-settings");
    await expect(settingsPanel).toBeVisible({ timeout: 15_000 });
    const wizardBtn = settingsPanel
      .getByRole("button", { name: /Ajouter un fournisseur IA/i })
      .first();
    await expect(wizardBtn).toBeVisible({ timeout: 10_000 });
    await wizardBtn.click();

    const wizard = page.getByTestId("provider-wizard-modal");
    await expect(wizard.getByTestId("provider-wizard-step-1")).toBeVisible({ timeout: 10_000 });
    await wizard.getByRole("button", { name: /Auto-hébergé privé/i }).click();
    await humanPause(page, 700);
    await wizard.locator('[data-testid^="provider-preset-"]').first().click();
    await wizard.getByTestId("provider-wizard-next").click();
    await expect(wizard.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });

    await wizard.getByTestId("provider-wizard-name").fill("Cible SSRF Cloud Metadata");
    await wizard.getByTestId("provider-wizard-endpoint").fill("https://169.254.169.254/v1");
    await humanPause(page, 900);
    await wizard.getByTestId("provider-wizard-test-detect").click();
    const ssrfAlert = wizard.locator('[role="alert"]').first();
    await expect(ssrfAlert).toBeVisible({ timeout: 12_000 });
    await humanPause(page, 1500);
    await demo.captureStep(
      3,
      "ssrf-metadata-bloque-fail-closed",
      "Adresse metadata cloud 169.254.169.254 rejetée fail-closed avant tout appel réseau",
    );
    await wizard
      .getByRole("button", { name: /Fermer l’assistant fournisseur|Annuler/i })
      .first()
      .click();
    await expect(wizard).toBeHidden({ timeout: 10_000 });

    await demo.goToSpace("connectors");
    const connPanel = page.locator("#space-panel-connectors");
    await expect(connPanel).toBeVisible({ timeout: 15_000 });
    const allowDirSummary = connPanel
      .locator("details summary")
      .filter({ hasText: /Autoriser un dossier en lecture/i })
      .first();
    if (await allowDirSummary.isVisible().catch(() => false)) {
      await allowDirSummary.click();
      await humanPause(page, 900);
    }
    await demo.captureStep(
      4,
      "connecteurs-allowlist-egress",
      "Allowlist de connecteurs et périmètres documentaires stricts",
    );

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "09 — Navigation Contrôlée & Egress Fail-Closed",
      promise:
        "Configuration d'automatisation navigateur F019 avec domaine local autorisé, contrôle anti-SSRF / allowlist dans Connecteurs, et traces auditables.",
      deploymentMode: "Local natif (unleashd + unleash-web + serveur HTTP local autorisé)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: ["Aucun (contrôle navigation et egress réseau)"],
      specFile: "apps/gui-renderer/e2e/demos/09-browser-automation-et-egress.spec.ts",
    });
  });
});
