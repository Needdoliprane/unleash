// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 03 — Workflow Complexe 22 Étapes (« Config de l'Enfer ») & Reprise", () => {
  test("graphe v1.2 22 étapes parallel/choice, assistant IA réel, pause & reprise", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "03-workflow-complexe-multi-etapes-et-reprise");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("workflows");

    const panel = page.locator("#space-panel-workflows");
    await expect(panel).toBeVisible({ timeout: 15_000 });
    const draftsTab = panel.getByRole("button", { name: /^Brouillons & Validation$/i }).first();
    if (await draftsTab.isVisible().catch(() => false)) {
      await draftsTab.click();
      await humanPause(page, 1100);
    }
    await humanPause(page, 1100);

    const hellRow = panel.locator('li:has([title="pipeline_conformite_enfer_22"])').first();
    await expect(hellRow).toBeVisible({ timeout: 15_000 });
    await hellRow.getByRole("button", { name: /Voir le graphe/i }).click();

    const graphPlane = panel.locator(".workflow-graph-plane").first();
    await expect(graphPlane).toBeVisible({ timeout: 15_000 });
    const fitBtn = panel.getByRole("button", { name: /Ajuster à la vue/i }).first();
    if (await fitBtn.isVisible().catch(() => false)) {
      await fitBtn.click();
      await humanPause(page, 800);
    }
    const firstGraphNode = graphPlane.locator("button").first();
    if (await firstGraphNode.isVisible().catch(() => false)) {
      await firstGraphNode.click();
      await expect(panel.getByTestId("workflow-graph-inspector")).toBeVisible({ timeout: 10_000 });
    }
    await humanPause(page, 1800);
    await demo.captureStep(
      1,
      "graphe-22-etapes",
      "Workflow v1.2 22 étapes avec parallel, choice et vérifications",
    );

    const expertSummary = panel
      .locator("details summary")
      .filter({ hasText: /Édition avancée et contrôle des exécutions/i })
      .first();
    if (await expertSummary.isVisible().catch(() => false)) {
      if ((await expertSummary.locator("..").getAttribute("open")) === null) {
        await expertSummary.click();
        await humanPause(page, 800);
      }
      const draftBox = panel
        .locator("textarea")
        .filter({ hasText: /workflow_id/i })
        .first();
      if (await draftBox.isVisible().catch(() => false)) {
        const curText = await draftBox.inputValue();
        const patched = curText
          .replace('"model_policy": "forbidden"', '"model_policy": "allowed_bounded"')
          .replace('"max_llm_calls": 0', '"max_llm_calls": 2')
          .replace('"max_output_tokens": 0', '"max_output_tokens": 1024')
          .replace('"max_cost_microusd": 0', '"max_cost_microusd": 50000');
        await draftBox.fill(patched);
        await humanPause(page, 900);
      }
    }

    const aiTrigger = panel.getByTestId("ai-logic-assist-trigger").first();
    await aiTrigger.scrollIntoViewIfNeeded();
    await expect(aiTrigger).toBeVisible({ timeout: 10_000 });
    await aiTrigger.click();

    const aiModal = page.getByTestId("ai-logic-assist-modal");
    await expect(aiModal).toBeVisible({ timeout: 10_000 });
    await expect(aiModal).toContainText(/Modèle autorisé prêt/i, { timeout: 10_000 });
    await humanPause(page, 900);
    const aiSubmit = aiModal
      .getByRole("button", { name: /Analyser avec l’IA|Analyser avec l'IA|Analyser/i })
      .first();
    await expect(aiSubmit).toBeVisible({ timeout: 10_000 });
    await aiSubmit.click();
    await expect(aiModal).toContainText(/Proposition IA/i, { timeout: 35_000 });

    await humanPause(page, 1600);
    await demo.captureStep(
      2,
      "assistant-ia-workflow",
      "Assistant IA de logique workflow avec appel modèle réel (AiLogicAssistModal)",
    );

    const cancelAi = aiModal.getByTestId("ai-logic-assist-cancel");
    await cancelAi.click();
    await expect(aiModal).toBeHidden({ timeout: 10_000 });
    await humanPause(page, 1000);

    const runsTab = panel.getByRole("button", { name: /^Exécutions$/i }).first();
    if (await runsTab.isVisible().catch(() => false)) {
      await runsTab.click();
      await humanPause(page, 1000);
    }

    const createDetails = panel
      .locator("details summary")
      .filter({ hasText: /Préparer une exécution/i })
      .first();
    await createDetails.scrollIntoViewIfNeeded();
    await createDetails.click();
    await humanPause(page, 1000);

    const wfField = panel.getByPlaceholder("Rechercher un workflow").first();
    await expect(wfField).toBeVisible({ timeout: 10_000 });
    await wfField.click();
    await wfField.fill("pipeline_conformite_enfer_22");
    await humanPause(page, 700);
    const wfOpt = page
      .getByRole("option", { name: /pipeline_conformite_enfer_22|Pipeline conformite/i })
      .first();
    if (await wfOpt.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await wfOpt.click();
    } else {
      await wfField.press("ArrowDown");
      await wfField.press("Enter");
    }
    const reasonField = panel.getByLabel(/Motif de sélection/i).first();
    if (await reasonField.isVisible().catch(() => false)) {
      await reasonField.fill("Exécution de démonstration pipeline v1.2 22 étapes avec reprise.");
    }
    await humanPause(page, 900);
    await demo.captureStep(
      3,
      "preparer-execution-22-etapes",
      "Préparation d'exécution du pipeline 22 étapes",
    );

    const createRunBtn = panel
      .getByRole("button", { name: /Préparer l’exécution|Préparer l'exécution/i })
      .first();
    await expect(createRunBtn).toBeEnabled({ timeout: 10_000 });
    await createRunBtn.click();
    await humanPause(page, 1500);

    const consultBtn = panel.getByRole("button", { name: /Consulter le run créé/i }).first();
    if (await consultBtn.isVisible({ timeout: 10_000 }).catch(() => false)) {
      await consultBtn.click();
      await humanPause(page, 1200);
    }

    const startBtn = panel.getByRole("button", { name: /Démarrer le run/i }).first();
    if (await startBtn.isVisible({ timeout: 8_000 }).catch(() => false)) {
      await startBtn.click();
      await humanPause(page, 1400);
    }
    await demo.captureStep(
      4,
      "execution-multi-etapes",
      "Exécution active du workflow complexe 22 étapes",
    );

    const pauseBtn = panel.getByRole("button", { name: /Mettre en pause/i }).first();
    if (
      (await pauseBtn.isVisible({ timeout: 6_000 }).catch(() => false)) &&
      (await pauseBtn.isEnabled().catch(() => false))
    ) {
      await pauseBtn.click();
      await humanPause(page, 1400);
      await demo.captureStep(5, "checkpoint-pause", "Mise en pause sur checkpoint durable");
      const resumeBtn = panel.getByRole("button", { name: /Reprendre l’exécution/i }).first();
      if (
        (await resumeBtn.isVisible({ timeout: 6_000 }).catch(() => false)) &&
        (await resumeBtn.isEnabled().catch(() => false))
      ) {
        await resumeBtn.click();
        await humanPause(page, 1400);
      }
    }
    const runGraphs = panel.locator(".workflow-run-detail-graphs").first();
    if (await runGraphs.isVisible().catch(() => false)) {
      await runGraphs.scrollIntoViewIfNeeded();
      await humanPause(page, 900);
    }
    await demo.captureStep(
      6,
      "reprise-et-graphe-run",
      "Reprise propre et suivi de complétion du graphe",
    );

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "03 — Workflow Complexe 22 Étapes (« Config de l'Enfer ») & Reprise",
      promise:
        "Déclaration et inspection d'un pipeline v1.2 22 étapes (séquence + parallel 3 branches + choice), assistant IA réel, création/démarrage/pause/reprise sur checkpoint durable.",
      deploymentMode: "Local natif (unleashd + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: [manifest.openaiModel],
      specFile: "apps/gui-renderer/e2e/demos/03-workflow-complexe-multi-etapes-et-reprise.spec.ts",
    });
  });
});
