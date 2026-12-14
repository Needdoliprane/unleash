// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K", () => {
  test("provenance Knowledge, Connecteurs + AssignDocumentScope, SkillDraftEditor, Palette ⌘K et thème Clair/Sombre", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const allowedDocsDir = manifest.allowedDocsDir;
    if (!allowedDocsDir) {
      throw new Error("allowedDocsDir requis dans DemoManifest");
    }

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-11`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "11-knowledge-studio-et-connecteurs");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. KnowledgeSpace : indexation, provenance & documents connectés
      await demo.goToSpace("knowledge");
      const rebuildBtn = page
        .getByRole("button", { name: /Construire l’index|Reconstruire l’index/i })
        .first();
      if (await rebuildBtn.isVisible().catch(() => false)) {
        await rebuildBtn.click();
        await humanPause(page, 900);
      }
      const refreshKnowledge = page
        .getByRole("button", { name: /Actualiser les résultats/i })
        .first();
      await expect(refreshKnowledge).toBeVisible({ timeout: 10_000 });
      await refreshKnowledge.click();

      const connectedDocs = page.locator("summary", { hasText: "Documents connectés" });
      await expect(connectedDocs).toBeVisible({ timeout: 10_000 });
      await connectedDocs.click();
      if (manifest.scribePublicUrl && manifest.aifmDocId) {
        const scribeLink = page.getByTestId("knowledge-scribe-link").first();
        await expect(scribeLink).toBeVisible({ timeout: 15_000 });
        await expect(scribeLink).toHaveAttribute(
          "href",
          `${manifest.scribePublicUrl.replace(/\/+$/, "")}#doc/${encodeURIComponent(manifest.aifmDocId)}`,
        );
      }
      await humanPause(page, 1300);
      await demo.captureStep(
        1,
        "knowledge-provenance-index",
        "KnowledgeSpace — recherche de connaissances, provenance & raccourci Scribe #doc/<doc_id>",
      );

      // 2. ConnectorsSpace : Comptes connectés (MCP) + autorisation d'un dossier local (`allowedDocsDir`)
      await demo.goToSpace("connectors");
      const accountsRegion = page.getByRole("region", { name: /Comptes documentaires connectés/i });
      await expect(accountsRegion).toBeVisible({ timeout: 15_000 });
      await expect(accountsRegion).toContainText(/MCP|FinOps|Actif/i);
      await humanPause(page, 1100);
      await demo.captureStep(
        2,
        "connectors-mcp-account",
        "ConnectorsSpace — compte MCP actif vérifié",
      );

      const foldersSection = page
        .locator(
          'section:has(> h3:text-is("Dossiers du projet")), [role="region"][aria-label*="Dossiers"]',
        )
        .first();
      await expect(foldersSection).toBeVisible({ timeout: 10_000 });
      const authFolderSummary = foldersSection
        .locator("summary", { hasText: "Autoriser un dossier en lecture" })
        .first();
      if (await authFolderSummary.isVisible().catch(() => false)) {
        const isOpen = await authFolderSummary.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        );
        if (!isOpen) await authFolderSummary.click();
      }
      const folderInput = foldersSection.locator('input[type="text"], input:not([type])').first();
      await expect(folderInput).toBeVisible({ timeout: 10_000 });
      await folderInput.fill(allowedDocsDir);
      await folderInput.press("Escape");
      await foldersSection.getByRole("button", { name: "Autoriser ce dossier" }).click();
      await expect(page.getByText(/docs-finops|Lecture|autorisé/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "connectors-allowed-folder",
        "Dossier documentaire autorisé via AssignDocumentScope",
      );

      // 3. StudioSpace : création et validation d'un brouillon via SkillDraftEditor (<summary>Nouvelle compétence</summary>)
      await demo.goToSpace("skills");
      const newSkillSummary = page.locator("summary", { hasText: "Nouvelle compétence" });
      await expect(newSkillSummary).toBeVisible({ timeout: 15_000 });
      await newSkillSummary.click();

      const createSkillBtn = page.getByRole("button", { name: "Créer le brouillon" });
      await expect(createSkillBtn).toBeEnabled({ timeout: 10_000 });
      await createSkillBtn.click();

      const validateSkillBtn = page.getByRole("button", { name: "Vérifier le brouillon" });
      await expect(validateSkillBtn).toBeEnabled({ timeout: 15_000 });
      await validateSkillBtn.click();
      await humanPause(page, 1300);
      await demo.captureStep(
        4,
        "studio-skill-draft-validated",
        "StudioSpace — SkillDraftEditor créé et vérifié",
      );

      // 4. Palette de commandes globale (`⌘K` / bouton Palette)
      await page.keyboard.press("Control+k");
      const palette = page.getByTestId("command-palette-dialog");
      await expect(palette).toBeVisible({ timeout: 10_000 });
      await palette.getByRole("searchbox").fill("PAR-SKILLS");
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "command-palette-global",
        "Palette de commandes globale (⌘K / Ctrl+K)",
      );
      await page.keyboard.press("Escape");
      await expect(palette).toBeHidden({ timeout: 10_000 });

      // 5. Bascule thème Clair -> Sombre puis retour Clair
      const themeToggle = page.getByTestId("theme-toggle");
      await expect(themeToggle).toBeVisible({ timeout: 10_000 });
      await themeToggle.click();
      await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
      await humanPause(page, 1400);
      await demo.captureStep(
        6,
        "dark-theme-accessible",
        "Thème sombre OVPT vérifié sans erreur ni débordement",
      );
      await themeToggle.click();

      await demo.finalize(context, {
        title: "11 — Knowledge, Studio Skills/Contrats, Connecteurs & Palette ⌘K",
        promise:
          "Index et provenance KnowledgeSpace, connecteurs MCP et autorisation documentaire AssignDocumentScope, édition/validation de compétence versionnée (SkillDraftEditor), palette ⌘K et thème Clair/Sombre.",
        deploymentMode: "Local natif (unleashd + unleash-web)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "11-knowledge-studio-et-connecteurs.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
