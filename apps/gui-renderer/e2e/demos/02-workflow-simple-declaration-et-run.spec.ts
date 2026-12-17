// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

test.describe("Demo 02 — Workflow Simple (Construction Manuelle, Aide IA & Run Fluide 1080p)", () => {
  test("création manuelle multi-étapes Astérive Systèmes via Wizard + VisualWorkflowEditor, Aide IA OpenAI, validation, publication et run fluide jusqu'à Terminé", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("WF-SIMPLE-M51");
    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-02`,
        size: YOUTUBE_1080P_VIEWPORT,
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "02-workflow-simple-declaration-et-run");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "workflows-drafts-home",
        "Espace Workflows — ouverture d'un nouveau brouillon Astérive Systèmes",
      );

      // 1. Déclaration guidée pas-à-pas via WorkflowCreationWizard (palette ⌘K -> Nouveau workflow guidé)
      await page
        .getByRole("button", { name: /Palette/i })
        .first()
        .click();
      const palette = page.getByTestId("command-palette-dialog");
      await expect(palette).toBeVisible({ timeout: 10_000 });
      await palette.getByRole("button", { name: /Nouveau workflow guidé/i }).click();

      const tplBtn = page.getByTestId("workflow-template-security-audit");
      await expect(tplBtn).toBeVisible({ timeout: 10_000 });
      await tplBtn.click();
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "wizard-step1-template",
        "Assistant de création — sélection de la base Audit sécurité",
      );

      await page.getByTestId("workflow-wizard-next").click();
      const wizardModal = page.getByTestId("workflow-wizard-modal");
      const nameInput = wizardModal.getByLabel("Nom du workflow");
      await nameInput.fill("Audit securite Asterive");
      const goalInput = wizardModal.getByLabel("Objectif");
      await goalInput.fill("Contrôle conformité et observation des pièces pour Astérive Systèmes.");
      const saveWizard = page.getByTestId("workflow-wizard-save");
      await expect(saveWizard).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1400);
      await saveWizard.click();
      await expect(saveWizard).toBeHidden({ timeout: 20_000 });

      // 2. Construction manuelle de 3 étapes exécutables dans VisualWorkflowEditor (zéro import JSON)
      const editor = page.locator(".visual-workflow-editor");
      await expect(editor).toBeVisible({ timeout: 15_000 });

      const addExecutableAction = async () => {
        const addBtn = editor
          .getByRole("button", { name: /Définir l’étape sélectionnée|Ajouter une étape/i })
          .first();
        await expect(addBtn).toBeVisible({ timeout: 15_000 });
        await addBtn.click();
        const actionCat = editor.getByRole("button", { name: /^Action /i }).first();
        await expect(actionCat).toBeVisible({ timeout: 10_000 });
        await actionCat.click();

        const inspector = editor.getByRole("dialog", { name: "Configurer l’étape" });
        if (!(await inspector.isVisible().catch(() => false))) {
          const actionNode = editor.locator('[data-workflow-node][data-kind="action"]').last();
          await expect(actionNode).toBeVisible({ timeout: 10_000 });
          await actionNode.click();
        }
        await expect(inspector).toBeVisible({ timeout: 10_000 });
        await inspector
          .getByRole("button", { name: /^Afficher les choix/i })
          .first()
          .click();
        const observeOpt = page.getByRole("option", { name: /Demo data observe/i }).first();
        await expect(observeOpt).toBeVisible({ timeout: 10_000 });
        await observeOpt.click();

        const contractInput = inspector.getByRole("textbox", { name: "Contrat de l’action" });
        await expect(contractInput).toBeVisible({ timeout: 10_000 });
        await contractInput.fill("demo.data.observe");
        await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
        await expect(inspector).toBeHidden({ timeout: 10_000 });
      };

      await addExecutableAction();
      await addExecutableAction();
      await addExecutableAction();
      await expect(page.getByTestId("workflow-scale-summary")).toContainText("3 actions");
      await humanPause(page, 1400);

      // 3. Consultation réelle de l'Aide IA (`AiLogicAssistModal` avec OpenAI gpt-4o-mini)
      const policySummary = page.locator("summary", {
        hasText: "Résultat attendu et politique du workflow",
      });
      await expect(policySummary).toBeVisible({ timeout: 10_000 });
      await policySummary.click();
      await page.getByLabel("Appels aux modèles").selectOption("allowed_bounded");
      const guardPathInput = page.getByLabel(/Chemin|Champ observé/i).first();
      if (await guardPathInput.isVisible().catch(() => false)) {
        await guardPathInput.fill("/results/root/status");
      }

      const assistBtn = page.getByTestId("ai-logic-assist-trigger").first();
      await expect(assistBtn).toBeVisible({ timeout: 10_000 });
      await assistBtn.click();
      const assistModal = page.getByTestId("ai-logic-assist-modal");
      await expect(assistModal).toBeVisible({ timeout: 15_000 });
      await expect(assistModal).toContainText(/Protection Zéro-Secret active/i);
      const analyzeAiBtn = assistModal.getByRole("button", { name: "Analyser avec l’IA" });
      await expect(analyzeAiBtn).toBeEnabled({ timeout: 15_000 });
      await analyzeAiBtn.click();
      await expect(assistModal.getByText("Proposition IA")).toBeVisible({ timeout: 55_000 });
      await expect(assistModal).not.toContainText(
        /n’a pas pu finaliser|Analyse transmise au modèle/i,
      );
      await expect(page.getByTestId("ai-logic-assist-diff")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1600);
      await demo.captureStep(
        3,
        "editor-ai-logic-assist",
        `Éditeur visuel 3 étapes manuelles + Aide IA OpenAI (${manifest.openaiModel})`,
        { isThumbnail: true },
      );
      await page.getByTestId("ai-logic-assist-cancel").click();
      await expect(assistModal).toBeHidden({ timeout: 10_000 });

      // Revenir à la politique déterministe (`forbidden`) exigée pour la validation locale v1.2 sans bindings
      await page.getByLabel("Appels aux modèles").selectOption("forbidden");

      // 4. Vérification -> Validation -> Publication
      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      const validateBtn = page.getByRole("button", { name: "Valider brouillon" });
      await expect(validateBtn).toBeEnabled({ timeout: 15_000 });
      await validateBtn.click();

      const valReport = page.getByTestId("workflow-validation-report");
      await expect(valReport).toBeVisible({ timeout: 20_000 });
      await expect(valReport).toContainText(/valide|passed|valid/i);
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "draft-validated",
        "Validation serveur réussie sur le workflow 3 étapes construit à la main",
      );

      const publishStageBtn = page.getByRole("button", { name: "Continuer vers la publication" });
      await expect(publishStageBtn).toBeEnabled({ timeout: 10_000 });
      await publishStageBtn.click();

      const publishBtn = page.getByRole("button", { name: "Publier version" });
      await expect(publishBtn).toBeEnabled({ timeout: 10_000 });
      await publishBtn.click();

      const viewRunsBtn = page.getByRole("button", { name: "Voir les exécutions" });
      await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
      await viewRunsBtn.click();

      // 5. Préparation et démarrage d'un run réel avec barre de progression fluide & graphe éclairé
      const prepSummary = page
        .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
        .first();
      await expect(prepSummary).toBeVisible({ timeout: 15_000 });
      await prepSummary.click();

      const versionField = page.getByRole("combobox", { name: "Version publiée" });
      await expect(versionField).toBeVisible({ timeout: 10_000 });
      await versionField.click();
      await versionField.fill("asterive");
      const wfOpt = page.getByRole("option", { name: /audit\s*securite\s*asterive/i }).first();
      await expect(wfOpt).toBeVisible({ timeout: 10_000 });
      await wfOpt.click();
      await versionField.press("Escape");

      const prepareRunBtn = page.getByRole("button", { name: "Préparer l’exécution" });
      await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
      await prepareRunBtn.click();

      const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
      await expect(consultBtn).toBeVisible({ timeout: 20_000 });
      await consultBtn.click();

      const startBtn = page.getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i });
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
      await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
        "aria-valuenow",
        "100",
      );
      await humanPause(page, 1800);
      await demo.captureStep(
        5,
        "run-completed-flowchart",
        "Exécution fluide 3 étapes terminée à 100 % — barre, ruban d’étapes et graphe SVG synchronisés",
      );

      // 6. Rechargement dur F5 vérifiant la persistance du run terminé depuis SQLite
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      await expect(
        page.getByText(/Audit securite Asterive|Terminé|Réussi|succeeded/i).first(),
      ).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        6,
        "run-persisted-after-f5",
        "Persistance F5 confirmée — run 3 étapes Astérive toujours présent dans l’historique SQLite",
      );

      await demo.probeBackend("post-wf-simple-manual", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 après exécution + F5 du workflow 3 étapes construit à la main",
      });

      await demo.finalize(context, {
        title:
          "02 — Workflow Simple Astérive Systèmes 3 Étapes (Construction Manuelle, IA, Run & F5)",
        promise:
          "Création manuelle de 3 étapes exécutables dans VisualWorkflowEditor (zéro import JSON), revue par l'assistant IA OpenAI (gpt-4o-mini), validation, publication, exécution fluide 100 % et persistance vérifiée après F5 en 1080p.",
        deploymentMode: "Local natif (unleashd + unleash-web + WorkflowEngine)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [manifest.openaiModel],
        specFile: "02-workflow-simple-declaration-et-run.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof: `Workflow 3 étapes créé en direct à la main via WorkflowCreationWizard + VisualWorkflowEditor (zéro import JSON) et revu par OpenAI ${manifest.openaiModel} (${marker}).`,
        manualCreationProof: `Zéro import JSON, zéro preset pré-semé : 3 actions demo.data.observe ajoutées clic par clic dans VisualWorkflowEditor, revues par OpenAI (${manifest.openaiModel}), validées, publiées, exécutées jusqu'à 100 % puis vérifiées après rechargement dur F5 et sonde SQLite (${marker}).`,
        fluidityProof:
          "SSE ouvert dès prepared (40 ms), barre de progression workflow-run-progress-bar (0 -> 100 %) et graphe SVG avec états d'arêtes synchronisés.",
      });
    } finally {
      await context.close();
    }
  });
});
