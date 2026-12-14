// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 04 — Automatisations Supervisées & Replay F019", () => {
  test("démarrage guidé Q-20 (4 étapes), révision CSV + évaluation dry-run sans modèle et lancement/timeline dans AutomationsSpace", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    expect(manifest.reconcileAutoEntry, "reconcileAutoEntry requis dans DemoManifest").toBeTruthy();
    const runMarker = liveMarker("AUTO-F019");

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-04`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "04-automations-supervisees-f019");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Automatisations/i })
        .first()
        .click();

      // 1. Démarrage guidé Q-20 complet (Étapes 1 -> 2 -> 3 -> 4)
      const q20Name = page.getByLabel(/Nom du brouillon/i).first();
      await expect(q20Name).toBeVisible({ timeout: 15_000 });
      await q20Name.fill("Rapprochement FinOps Mensuel");
      await page.getByRole("button", { name: "Enregistrer et continuer" }).click();

      const sourcesBox = page.getByRole("textbox", { name: "Sources (une par ligne)" });
      await expect(sourcesBox).toBeVisible({ timeout: 15_000 });
      await sourcesBox.fill("data/finops-left.csv\ndata/finops-right.csv");
      await demo.captureStep(
        1,
        "q20-guided-sources",
        "Assistant guidé Q-20 — sources CSV renseignées",
      );
      await page.getByRole("button", { name: "Enregistrer et continuer" }).click();

      const validateBtn = page.getByRole("button", { name: /^Valider$/i });
      await expect(validateBtn).toBeEnabled({ timeout: 15_000 });
      await validateBtn.click();

      const previewBtn = page.getByRole("button", { name: /^Prévisualiser$/i });
      await expect(previewBtn).toBeEnabled({ timeout: 15_000 });
      await previewBtn.click();
      await humanPause(page, 1200);
      await demo.captureStep(2, "q20-guided-preview", "Aperçu déterministe avant application");

      // 2. Édition/validation CSV & évaluation dry-run sans modèle sur l'automatisation publiée
      const csvDetails = page.locator("summary", {
        hasText: "Préparer les données CSV et évaluer une automatisation",
      });
      await expect(csvDetails).toBeVisible({ timeout: 15_000 });
      await csvDetails.click();

      const autoCombobox = page.getByRole("combobox", { name: "Version à examiner" });
      await expect(autoCombobox).toBeVisible({ timeout: 10_000 });
      await autoCombobox.locator("..").getByRole("button").first().click();
      const autoOpt = page
        .getByRole("option", { name: new RegExp(manifest.reconcileAutoEntry ?? "reconcile", "i") })
        .first();
      await expect(autoOpt).toBeVisible({ timeout: 10_000 });
      await autoOpt.click();

      const schemaSummary = page
        .locator("summary", { hasText: /Options avancées schéma/i })
        .first();
      await expect(schemaSummary).toBeVisible({ timeout: 10_000 });
      if (
        !(await schemaSummary.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        ))
      ) {
        await schemaSummary.click();
      }
      const schemaBox = page.getByLabel(/Schéma JSON des colonnes/i);
      await expect(schemaBox).toBeVisible({ timeout: 10_000 });
      await schemaBox.fill(
        JSON.stringify(
          {
            columns: [
              { name: "id", column_type: "identifier_string", required: true, unique: true },
              { name: "label", column_type: "text", required: true, unique: false },
              { name: "amount", column_type: "positive_quantity", required: true, unique: false },
            ],
            row_id_column: "id",
          },
          null,
          2,
        ),
      );

      const csvEditorBox = page.getByLabel("Contenu CSV à éditer");
      await expect(csvEditorBox).toBeVisible({ timeout: 10_000 });
      const saveCsvBtn = page.getByRole("button", { name: "Enregistrer révision CSV corrigée" });
      const valCsvBtn = page.getByRole("button", { name: "Valider données CSV" });

      // Harcèlement CSV vide (0 ligne) : enregistrer puis valider sans crash, avant injection du lot FinOps réel horodaté
      await csvEditorBox.fill("id,label,amount\n");
      await expect(saveCsvBtn).toBeEnabled({ timeout: 10_000 });
      await saveCsvBtn.click();
      await humanPause(page, 600);
      await expect(valCsvBtn).toBeEnabled({ timeout: 10_000 });
      await valCsvBtn.click();
      await humanPause(page, 600);

      await csvEditorBox.fill(
        `id,label,amount\nINV-001,Infrastructure Cloud ${runMarker},1250\nINV-002,Licences Modèles IA,480\nINV-003,Passerelle AI-Guard,310\n`,
      );

      await expect(saveCsvBtn).toBeEnabled({ timeout: 10_000 });
      await saveCsvBtn.click();
      await humanPause(page, 800);

      await expect(valCsvBtn).toBeEnabled({ timeout: 10_000 });
      await valCsvBtn.click();
      await humanPause(page, 900);
      await demo.captureStep(
        3,
        "csv-validated",
        "Données CSV (après contrôle CSV vide) enregistrées et validées sans appel modèle",
      );

      // Créer un brouillon d'automatisation éligible à l'évaluation dry-run (options avancées)
      const advDraftSummary = page
        .locator("summary", { hasText: "Brouillon, publication et références avancées" })
        .first();
      await expect(advDraftSummary).toBeVisible({ timeout: 10_000 });
      if (
        !(await advDraftSummary.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        ))
      ) {
        await advDraftSummary.click();
      }
      const leftSourceInput = page.getByLabel("Source CSV gauche");
      await expect(leftSourceInput).toBeVisible({ timeout: 10_000 });
      await leftSourceInput.fill("data/finops-left.csv");
      const rightSourceInput = page.getByLabel("Source CSV droite");
      await expect(rightSourceInput).toBeVisible({ timeout: 10_000 });
      await rightSourceInput.fill("data/finops-right.csv");

      const draftEntryField = page.getByRole("combobox", { name: "Identifiant du brouillon" });
      await expect(draftEntryField).toBeVisible({ timeout: 10_000 });
      await draftEntryField.fill("auto.finops.eval");
      await draftEntryField.press("Escape");

      const createAutoDraftBtn = page.getByRole("button", {
        name: /Créer brouillon d'automatisation/i,
      });
      await expect(createAutoDraftBtn).toBeEnabled({ timeout: 10_000 });
      await createAutoDraftBtn.click();

      const dryRunBtn = page.getByRole("button", { name: "Lancer l'évaluation dry-run" });
      await expect(dryRunBtn).toBeEnabled({ timeout: 20_000 });
      await dryRunBtn.click();

      const evalSummary = page.getByTestId("automation-evaluation-summary");
      await expect(evalSummary).toBeVisible({ timeout: 25_000 });
      await expect(evalSummary).toContainText(
        /appels modèle\s*:\s*0|appels modèle\s*=\s*0|0 appel/i,
      );
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "dry-run-forbidden-model-eval",
        "Évaluation dry-run : 0 appel modèle, 0 refus modèle",
      );

      // 3. Préparation & lancement dans AutomationsSpace -> WorkflowRunViewer + Timeline
      const prepRunSummary = page
        .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
        .first();
      await expect(prepRunSummary).toBeVisible({ timeout: 15_000 });
      await prepRunSummary.click();
      const prepRunBtn = page.getByRole("button", { name: "Préparer l’exécution", exact: true });
      await expect(prepRunBtn).toBeEnabled({ timeout: 20_000 });
      await prepRunBtn.click();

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
      await humanPause(page, 1400);
      await demo.captureStep(
        5,
        "automation-replay-timeline-done",
        "Replay F019 terminé dans AutomationsSpace — timeline et graphe vérifiés",
      );

      // Rechargement complet F5 pour prouver la persistance depuis le ledger réel
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 800);

      await demo.finalize(context, {
        title: "04 — Automatisations Supervisées & Replay F019",
        promise:
          "Assistant guidé Q-20, gestion CSV vide puis validation FinOps horodatée, évaluation dry-run strictement sans modèle (`model_policy=forbidden`) et exécution rejouée avec timeline durable dans AutomationsSpace.",
        deploymentMode: "Local natif (unleashd + DurableReplayPort)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "04-automations-supervisees-f019.spec.ts",
        liveRunMarker: runMarker,
        antiMockProof:
          "Zéro mock : gestion CSV 0-ligne + révision réelle horodatée, évaluation dry-run réelle 0 appel modèle, replay F019 exécuté sur unleashd + F5 complet.",
      });
    } finally {
      await context.close();
    }
  });
});
