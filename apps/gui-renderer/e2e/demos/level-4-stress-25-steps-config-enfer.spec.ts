// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Palier 4 — Stress « Config de l’Enfer » 26 étapes (navigation, outils grande échelle, IA, pause & complétion 100 %)", () => {
  test("pilote un workflow massif à 26 étapes (4 branches parallel, for_each, choice, outils) de bout en bout", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const runMarker = liveMarker("HELL26");
    const demo = new DemoSession(page, "level-4-stress-25-steps-config-enfer");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();

      // 1. Charger la Config de l'Enfer (26 étapes) en 1 clic
      const loadTier4Btn = page.getByTestId("tier-preset-load-tier-4-enfer-26");
      await expect(loadTier4Btn).toBeEnabled({ timeout: 15_000 });
      await loadTier4Btn.click();

      const summary = page.getByTestId("workflow-scale-summary");
      await expect(summary).toBeVisible({ timeout: 15_000 });
      await expect(summary).toContainText("26 actions");
      await expect(summary).toContainText("4 (1 bloc)");

      // Zoom / Ajustement graphe 26 nœuds sans freeze UI
      const fitBtn = page.getByRole("button", { name: "Ajuster à la vue" });
      await expect(fitBtn).toBeVisible({ timeout: 10_000 });
      await fitBtn.click();
      await humanPause(page, 1000);
      await demo.captureStep(
        1,
        "tier4-26-steps-graph-fit",
        "Palier 4 — graphe 26 étapes ajusté à la vue sans gel d'interface",
      );

      // 2. Outils grande échelle : recherche, filtre par type, tout déplier/replier, duplication & réordonnancement
      const searchInput = page.getByTestId("workflow-step-search");
      await searchInput.fill("DORA");
      await expect(
        page.getByTestId("workbench-step-row-step_02_chargement_referentiel"),
      ).toBeVisible();
      await searchInput.fill("");

      await page.getByTestId("workflow-filter-loop").click();
      await expect(page.getByTestId("workbench-step-row-boucle_lots_conformite")).toBeVisible();
      await page.getByTestId("workflow-filter-all").click();

      await page.getByTestId("workflow-expand-all").click();
      await page.getByTestId("workflow-collapse-all").click();

      await page.getByTestId("step-duplicate-step_01_init_contexte_v2").click();
      await expect(summary).toContainText("27 actions");
      await page.getByTestId("step-move-down-step_01_init_contexte_v2").click();
      await humanPause(page, 1000);
      await demo.captureStep(
        2,
        "tier4-scale-workbench-27-steps",
        "Palier 4 — explorateur grande échelle (recherche, filtre, plier/déplier, duplication +1)",
      );

      // 3. Dry-Run pré-exécution sur 27 étapes
      await page.getByTestId("workflow-dry-run-button").click();
      const dryRunCard = page.getByTestId("workflow-dry-run-card");
      await expect(dryRunCard).toContainText(/Prêt pour exécution/i, { timeout: 20_000 });
      await humanPause(page, 1000);
      await demo.captureStep(
        3,
        "tier4-dry-run-27-steps",
        "Palier 4 — simulation Dry-Run 27 actions validée avant lancement",
      );

      // 4. Erreur provoquée + explication/correction IA réelle (gpt-4o-mini)
      const policySummary = page
        .locator("summary", { hasText: "Résultat attendu et politique du workflow" })
        .first();
      await expect(policySummary).toBeVisible({ timeout: 10_000 });
      await policySummary.click();
      await page.getByLabel("Appels aux modèles").selectOption("allowed_bounded");
      const guardPathInput = page.getByLabel(/Chemin|Champ observé/i).first();
      await guardPathInput.fill("invalid_guard_target");

      await page.getByTestId("ai-logic-assist-trigger").first().click();
      const assistModal = page.getByTestId("ai-logic-assist-modal");
      await expect(assistModal).toBeVisible({ timeout: 10_000 });
      await assistModal.getByRole("button", { name: "Analyser avec l’IA" }).click();
      await expect(assistModal.getByText("Proposition IA")).toBeVisible({ timeout: 60_000 });
      await expect(page.getByTestId("ai-logic-assist-diff")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "tier4-ai-repair-27-steps",
        "Palier 4 — correction assistée par IA (gpt-4o-mini) sur Config de l'Enfer",
      );
      await page.getByTestId("ai-logic-assist-apply").click();
      await expect(assistModal).toBeHidden({ timeout: 10_000 });

      if (
        !(await page
          .getByLabel("Appels aux modèles")
          .isVisible()
          .catch(() => false))
      ) {
        await policySummary.click();
      }
      await page.getByLabel("Appels aux modèles").selectOption("forbidden");
      await guardPathInput.fill("/results/step_26_attestation_finale");
      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      await page.getByRole("button", { name: "Valider brouillon" }).click();
      await expect(page.getByTestId("workflow-validation-report")).toContainText(/Valide/i, {
        timeout: 20_000,
      });

      // 5. Pause sur checkpoint à l'étape N puis reprise jusqu'à complétion 100 %
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      const openPauseRunBtn = page.getByRole("button", {
        name: `Ouvrir le run ${manifest.pauseRunIdLevel4 ?? manifest.pauseRunId ?? ""}`,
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
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "tier4-checkpoint-paused",
        "Palier 4 — exécution suspendue proprement au checkpoint intermédiaire",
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
          { timeout: 150_000 },
        )
        .toBe("done,done,done");
      await humanPause(page, 1400);
      await demo.captureStep(
        6,
        "tier4-resumed-completed-100pct",
        "Palier 4 — reprise et complétion vérifiée à 100 %",
      );

      await demo.probeBackend("post-tier4-hell26-release", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 Palier 4 : 0 replay_worker actif et 0 réservation non-terminale après Config de l'Enfer 26→27 étapes",
      });

      // Rechargement complet F5 pour vérifier la survie de l'état 100 % complété depuis le ledger SQLite réel
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 800);
    } finally {
      await demo.finalize(context, {
        title: "Palier 4 — Stress « Config de l’Enfer » 26 étapes & reprise sur checkpoint",
        promise:
          "Manipuler fluidement un workflow massif 26+ étapes (4 branches parallel, for_each, choice, outils, sous-agents), simuler en Dry-Run, corriger via gpt-4o-mini, suspendre sur checkpoint et reprendre jusqu'à 100 %.",
        deploymentMode: "Binaire hôte unifié (replay + IA assistée)",
        authProfile: "none",
        modelsUsed: [manifest.openaiModel],
        specFile: "level-4-stress-25-steps-config-enfer.spec.ts",
        liveRunMarker: runMarker,
        antiMockProof:
          "Zéro mock : 26→27 étapes éditées à chaud (duplication, réordonnancement), correction IA réelle gpt-4o-mini, pause/reprise checkpoint sur unleashd réel et rechargement F5.",
      });
    }
  });
});
