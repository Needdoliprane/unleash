// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K", () => {
  test("Knowledge provenance, Studio SkillDraftEditor, Connecteurs, palette ⌘K et thème Clair/Sombre", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "11-knowledge-studio-et-connecteurs");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

    await demo.goToSpace("knowledge");
    const knowPanel = page.locator("#space-panel-knowledge");
    await expect(knowPanel).toBeVisible({ timeout: 15_000 });
    const searchInput = knowPanel.locator('input[type="search"], input[type="text"]').first();
    if (await searchInput.isVisible().catch(() => false)) {
      await searchInput.fill("finops");
      await humanPause(page, 1000);
    }
    await humanPause(page, 1200);
    await demo.captureStep(
      1,
      "knowledge-provenance",
      "Espace Knowledge : recherche, indexation et provenance",
    );

    await demo.goToSpace("connectors");
    const connPanel = page.locator("#space-panel-connectors");
    await expect(connPanel).toBeVisible({ timeout: 15_000 });
    const allowDirSummary = connPanel
      .locator("details summary")
      .filter({ hasText: /Autoriser un dossier en lecture/i })
      .first();
    if (await allowDirSummary.isVisible().catch(() => false)) {
      await allowDirSummary.click();
      await humanPause(page, 1000);
    }
    await demo.captureStep(
      2,
      "connecteurs-et-dossiers",
      "Espace Connecteurs : comptes connectés et dossiers autorisés",
    );

    await demo.goToSpace("skills");
    const studioPanel = page.locator("#space-panel-skills");
    await expect(studioPanel).toBeVisible({ timeout: 15_000 });
    await expect(studioPanel).toContainText(/controle-finops-guardport|auditeur-finops/i, {
      timeout: 15_000,
    });
    await humanPause(page, 1400);
    await demo.captureStep(
      3,
      "studio-skills-et-roles",
      "Studio : Skills et Rôles versionnés avec contrat et provenance",
    );

    const openEditorBtn = studioPanel
      .getByRole("button", { name: /Nouveau|Brouillon|Éditer|Créer/i })
      .first();
    if (await openEditorBtn.isVisible().catch(() => false)) {
      await openEditorBtn.click();
      await humanPause(page, 1100);
    }
    await demo.captureStep(
      4,
      "editeur-skill-contrat",
      "Éditeur SkillDraftEditor et validation structurelle",
    );

    const modKey = process.platform === "darwin" ? "Meta+k" : "Control+k";
    await page.keyboard.press(modKey);
    const palette = page.getByTestId("command-palette-dialog");
    await expect(palette).toBeVisible({ timeout: 10_000 });
    await page.locator("#palette-search-input").fill("Garde");
    await humanPause(page, 1300);
    await demo.captureStep(5, "palette-globale-cmd-k", "Palette de commandes globale ⌘K");
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden({ timeout: 8_000 });

    const themeToggle = page.getByTestId("theme-toggle");
    await expect(themeToggle).toBeVisible({ timeout: 8_000 });
    await themeToggle.click();
    await humanPause(page, 1300);
    await demo.captureStep(
      6,
      "theme-clair-sombre",
      "Bascule instantanée entre thème Clair et Sombre",
    );
    await themeToggle.click();
    await humanPause(page, 800);

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K",
      promise:
        "Découverte Knowledge avec provenance, Connecteurs & dossiers autorisés, Studio Skills/Rôles versionnés, palette globale ⌘K et bascule Clair/Sombre.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: ["Aucun (Knowledge, Studio, Connecteurs et ergonomie UI)"],
      specFile: "apps/gui-renderer/e2e/demos/11-knowledge-studio-et-connecteurs.spec.ts",
    });
  });
});
