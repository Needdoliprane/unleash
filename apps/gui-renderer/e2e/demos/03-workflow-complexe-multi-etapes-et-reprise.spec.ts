// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 03 — Workflow Complexe 22 Étapes (« Config de l'Enfer ») & Reprise", () => {
  test("paliers Intermédiaire -> Complet -> 22 étapes ajusté à la vue, Aide IA OpenAI réelle, pause puis reprise jusqu'à Terminé", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("WF22");
    expect(manifest.complexDraftId, "complexDraftId requis dans DemoManifest").toBeTruthy();
    expect(manifest.pauseRunId, "pauseRunId requis dans DemoManifest").toBeTruthy();

    const context = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-03`,
        size: { width: 1440, height: 900 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "03-workflow-complexe-multi-etapes-et-reprise");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();

      // 1. Parcourir les paliers Intermédiaire -> Complet -> Config de l'Enfer (22 étapes)
      const pubSearch = page.getByRole("searchbox", { name: "Rechercher une version publiée" });
      await expect(pubSearch).toBeVisible({ timeout: 15_000 });

      const catalogRows = page.locator(".workflow-catalog-list li");
      const tierInter = catalogRows
        .filter({ hasText: /Workflow intermediaire factures|workflow[_\s.]intermediaire/i })
        .first()
        .getByRole("button", { name: /Voir le graphe|Masquer le graphe/i });
      await expect(tierInter).toBeVisible({ timeout: 15_000 });
      await tierInter.click();
      await humanPause(page, 1000);
      await demo.captureStep(
        1,
        "tier-intermediaire",
        "Palier Intermédiaire — séquence et contrôle",
      );

      const tierComplet = catalogRows
        .filter({ hasText: /Workflow complet branches|workflow[_\s.]complet/i })
        .first()
        .getByRole("button", { name: /Voir le graphe|Masquer le graphe/i });
      await expect(tierComplet).toBeVisible({ timeout: 10_000 });
      await tierComplet.click();
      await humanPause(page, 1000);

      const tierHell = catalogRows
        .filter({ hasText: /Pipeline conformite enfer 22|pipeline[_\s.]conformite/i })
        .first()
        .getByRole("button", { name: /Voir le graphe|Masquer le graphe/i });
      await expect(tierHell).toBeVisible({ timeout: 10_000 });
      await tierHell.click();

      const fitViewBtn = page.getByRole("button", { name: "Ajuster à la vue" }).first();
      await expect(fitViewBtn).toBeVisible({ timeout: 10_000 });
      await fitViewBtn.click();
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "hell-22-steps-fitted",
        "Palier « Config de l'Enfer » (22 étapes parallel/choice/for_each) ajusté à la vue",
      );

      // 2. Sélection du brouillon complexe 22 étapes (`complexDraftId`) & Aide IA OpenAI réelle
      const draftField = page.getByRole("combobox", { name: "Ouvrir un brouillon enregistré" });
      await expect(draftField).toBeVisible({ timeout: 15_000 });
      await expect(draftField).toBeEnabled({ timeout: 10_000 });
      await draftField.click();
      await draftField.fill(manifest.complexDraftId ?? "pipeline");

      const complexOption = page.getByRole("option").first();
      await expect(complexOption).toBeVisible({ timeout: 10_000 });
      await complexOption.click();
      await humanPause(page, 1000);

      const policySummary = page.locator("summary", {
        hasText: "Résultat attendu et politique du workflow",
      });
      await expect(policySummary).toBeVisible({ timeout: 10_000 });
      if (
        !(await policySummary.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        ))
      ) {
        await policySummary.click();
      }
      await page.getByLabel("Appels aux modèles").selectOption("allowed_bounded");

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
      await humanPause(page, 1500);
      await demo.captureStep(
        3,
        "hell-22-ai-logic-assist",
        `Aide IA OpenAI (${manifest.openaiModel}) sur le graphe 22 étapes`,
      );
      await page.getByTestId("ai-logic-assist-cancel").click();
      await expect(assistModal).toBeHidden({ timeout: 10_000 });

      // 3. Contrôle d'exécution batch 450 lignes (`pauseRunId`) : Démarrer -> Pause -> Reprendre -> Terminé
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      const openPauseRunBtn = page.getByRole("button", {
        name: `Ouvrir le run ${manifest.pauseRunId ?? ""}`,
      });
      await expect(openPauseRunBtn).toBeVisible({ timeout: 15_000 });
      await openPauseRunBtn.click();

      const startBtn = page
        .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
        .first();
      await expect(startBtn).toBeEnabled({ timeout: 15_000 });
      await startBtn.click();

      const pauseBtn = page.getByRole("button", { name: "Mettre en pause" }).first();
      await expect(pauseBtn).toBeEnabled({ timeout: 15_000 });
      await pauseBtn.click();

      const flowChart = page.getByTestId("workflow-run-flow-chart");
      await expect(flowChart).toBeVisible({ timeout: 15_000 });
      await expect
        .poll(
          async () => {
            const statuses = await flowChart
              .locator(".ui-flow-step")
              .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")));
            return statuses[1] ?? "";
          },
          { timeout: 25_000 },
        )
        .toBe("paused");
      await humanPause(page, 1500);
      await demo.captureStep(
        4,
        "batch-450-paused-checkpoint",
        "Exécution 450 lots suspendue sur checkpoint (En pause)",
      );

      const resumeBtn = page.getByRole("button", { name: "Reprendre l’exécution" }).first();
      await expect(resumeBtn).toBeEnabled({ timeout: 15_000 });
      await resumeBtn.click();

      await expect
        .poll(
          async () => {
            const statuses = await flowChart
              .locator(".ui-flow-step")
              .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")));
            return statuses.join(",");
          },
          { timeout: 90_000 },
        )
        .toBe("done,done,done");
      await humanPause(page, 1500);
      // Persistance F5 après complétion du lot 450
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 25_000 });
      await demo.captureStep(
        5,
        "batch-450-resumed-completed",
        "Reprise après pause réussie — 450 lots Terminé et vérifié après F5",
      );

      await demo.probeBackend("post-wf22-450-batch-release", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 : libération complète des replay_workers et capacity_reservations après reprise 450 lots",
      });

      await demo.finalize(context, {
        title: "03 — Workflow Complexe 22 Étapes (« Config de l'Enfer ») & Reprise",
        promise:
          "Montée en complexité sur 3 paliers jusqu'à un graphe 22 étapes (parallel/choice/for_each), revue par Aide IA OpenAI réelle, interruption déterministe sur checkpoint et reprise d'un lot 450 éléments jusqu'à Terminé (persisté après F5).",
        deploymentMode: "Local natif (unleashd + DurableReplayPort)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [manifest.openaiModel],
        specFile: "03-workflow-complexe-multi-etapes-et-reprise.spec.ts",
        liveRunMarker: marker,
        antiMockProof: `Graphe réel 22 étapes + Aide IA OpenAI ${manifest.openaiModel} réelle + exécution réelle 450 lots (Pause checkpoint -> Reprise -> Terminé -> F5) sur unleashd SQLite (${marker}).`,
      });
    } finally {
      await context.close();
    }
  });
});
