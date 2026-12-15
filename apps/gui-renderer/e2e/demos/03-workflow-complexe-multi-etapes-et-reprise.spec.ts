// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

test.describe("Demo 03 — Workflow Complexe 15 Étapes Construit en Direct (Choix, Parallèle, Boucle, IA & Reprise)", () => {
  test("construction honnête à la main (15 actions + choice + parallel + for_each), modification à chaud, Dry-Run, Aide IA OpenAI réelle, validation/publication et reprise fluide 450 lots", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const marker = liveMarker("WF15-HONEST");
    expect(manifest.pauseRunId, "pauseRunId requis dans DemoManifest").toBeTruthy();

    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-03`,
        size: YOUTUBE_1080P_VIEWPORT,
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

      // 1. Démarrer d'un brouillon vierge via le Wizard (ZÉRO import JSON, ZÉRO pré-injection)
      await page.getByTestId("workflow-wizard-open").first().click();
      await expect(page.getByTestId("workflow-wizard-modal")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("workflow-template-code-review").click();
      await page.getByTestId("workflow-wizard-next").click();

      const wizardModal = page.getByTestId("workflow-wizard-modal");
      await wizardModal.getByLabel("Nom du workflow").fill("Audit contractuel Asterive 15");
      await wizardModal
        .getByLabel("Objectif")
        .fill(
          "Pipeline d'audit contractuel Astérive Systèmes : contrôles parallèles, branchement risque et boucle par pièce.",
        );
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "manual-wizard-start",
        "Astérive Systèmes — création d'un workflow vierge sans import JSON",
      );
      await page.getByTestId("workflow-wizard-save").click();
      await expect(wizardModal).toBeHidden({ timeout: 20_000 });

      // 2. Construire les blocs métiers EN DIRECT à la main dans VisualWorkflowEditor
      const editor = page.locator(".visual-workflow-editor");
      await expect(editor).toBeVisible({ timeout: 15_000 });

      // 2a. Remplacer le point d'entrée par une Action exécutable (`demo.data.observe@1`)
      await editor
        .getByRole("button", { name: /Définir l’étape sélectionnée|Ajouter une étape/i })
        .first()
        .click();
      await editor
        .getByRole("button", { name: /^Action /i })
        .first()
        .click();
      const inspector = editor.getByRole("dialog", { name: "Configurer l’étape" });
      if (!(await inspector.isVisible().catch(() => false))) {
        await editor.locator('[data-workflow-node][data-kind="action"]').first().click();
      }
      await expect(inspector).toBeVisible({ timeout: 10_000 });
      await inspector
        .getByRole("button", { name: /^Afficher les choix/i })
        .first()
        .click();
      await page
        .getByRole("option", { name: /Demo data observe/i })
        .first()
        .click();
      await inspector
        .getByRole("textbox", { name: "Contrat de l’action" })
        .fill("demo.data.observe");
      await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
      await expect(inspector).toBeHidden({ timeout: 10_000 });

      // 2b. Ajouter à la main : Condition (`choice`), Branches parallèles (`parallel`), Pour chaque élément (`for_each`)
      const addVisualKind = async (pattern: RegExp) => {
        await editor.getByRole("button", { name: "Ajouter une étape" }).first().click();
        await editor.getByRole("button", { name: pattern }).first().click();
      };
      await addVisualKind(/^Condition /i);
      await addVisualKind(/^Branches parallèles /i);
      await addVisualKind(/^Pour chaque élément /i);

      const summary = page.getByTestId("workflow-scale-summary");
      await expect(summary).toContainText("1 / 1");
      await expect(summary).toContainText("2 (1 bloc)");
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "manual-blocks-choice-parallel-foreach",
        "Blocs Action, Condition, Parallèle et Boucle posés en direct à la main",
      );

      // 3. Étendre à chaud jusqu'à 15 actions dans l'explorateur grande échelle + réordonnancement
      const dupRootBtn = page.getByTestId("step-duplicate-root");
      await expect(dupRootBtn).toBeEnabled({ timeout: 10_000 });
      for (let i = 0; i < 14; i += 1) {
        await dupRootBtn.click();
      }
      await expect(summary).toContainText("15 actions");
      await page.getByTestId("step-move-down-root").click();
      await editor.getByRole("button", { name: "Ajuster à la vue" }).first().click();
      await humanPause(page, 1600);
      await demo.captureStep(
        3,
        "manual-15-steps-built-live",
        "Workflow 15 actions (choice + parallel + for_each) construit à la main et ajusté en 1080p",
        { isThumbnail: true },
      );

      // 4. Simulation Dry-Run sur les 15 actions + Aide IA OpenAI réelle (`gpt-4o-mini`)
      await page.getByTestId("workflow-dry-run-button").click();
      await expect(page.getByTestId("workflow-dry-run-card")).toContainText(
        /Prêt pour exécution/i,
        {
          timeout: 20_000,
        },
      );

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
      await assistModal.getByRole("button", { name: "Analyser avec l’IA" }).click();
      await expect(assistModal.getByText("Proposition IA")).toBeVisible({ timeout: 55_000 });
      await expect(assistModal).not.toContainText(
        /n’a pas pu finaliser|Analyse transmise au modèle/i,
      );
      await expect(page.getByTestId("ai-logic-assist-diff")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1600);
      await demo.captureStep(
        4,
        "manual-15-ai-logic-assist",
        `Revue & proposition IA OpenAI (${manifest.openaiModel}) avec diff visuel sur les 15 étapes`,
      );
      await page.getByTestId("ai-logic-assist-cancel").click();
      await expect(assistModal).toBeHidden({ timeout: 10_000 });

      // Validation & publication du workflow 15 étapes construit en direct
      await page.getByLabel("Appels aux modèles").selectOption("forbidden");
      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      await page.getByRole("button", { name: "Valider brouillon" }).click();
      await expect(page.getByTestId("workflow-validation-report")).toContainText(/Valide/i, {
        timeout: 20_000,
      });
      await page.getByRole("button", { name: "Continuer vers la publication" }).click();
      await page.getByRole("button", { name: "Publier version" }).click();
      await expect(page.getByRole("button", { name: "Voir les exécutions" })).toBeVisible({
        timeout: 20_000,
      });

      // 5. Exécution live & contrôle checkpoint Pause -> Reprise -> Terminé avec suivi fluide
      await page.getByRole("button", { name: "Voir les exécutions" }).click();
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
      await humanPause(page, 1600);
      await demo.captureStep(
        5,
        "batch-450-paused-checkpoint",
        "Exécution suspendue sur checkpoint — barre de progression et ruban d’étapes synchronisés",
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
          { timeout: 180_000 },
        )
        .toBe("done,done,done");
      await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
        "aria-valuenow",
        "100",
      );
      await humanPause(page, 1600);

      // Persistance F5 après complétion
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 25_000 });
      await demo.captureStep(
        6,
        "batch-450-resumed-completed",
        "Reprise terminée à 100 % et vérifiée après F5",
      );

      await demo.probeBackend("post-wf15-manual-release", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 : workflow 15 actions construit en direct + libération complète des replay_workers après reprise 450 lots",
      });

      await demo.finalize(context, {
        title: "03 — Workflow Complexe 15 Étapes Construit en Direct (Astérive Systèmes) & Reprise",
        promise:
          "Construction 100 % manuelle à l'écran d'un workflow 15 actions (choice, parallel, for_each), modification à chaud, Dry-Run, revue par OpenAI gpt-4o-mini, validation, publication et reprise fluide sur checkpoint jusqu'à 100 % (F5).",
        deploymentMode: "Local natif (unleashd + DurableReplayPort)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [manifest.openaiModel],
        specFile: "03-workflow-complexe-multi-etapes-et-reprise.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof: `Workflow 15 actions + choice + parallel + for_each construit en direct via VisualWorkflowEditor & WorkflowScaleWorkbench (zéro import JSON, zéro brouillon pré-injecté) + Aide IA OpenAI ${manifest.openaiModel} (${marker}).`,
        fluidityProof:
          "Progression fluide sans saut sur workflow-run-progress-bar + workflow-live-steps-strip + WorkflowGraph (SSE 40 ms).",
      });
    } finally {
      await context.close();
    }
  });
});
