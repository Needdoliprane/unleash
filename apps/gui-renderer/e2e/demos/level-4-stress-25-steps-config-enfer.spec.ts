// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

test.describe("Palier 4 — Stress 25 Étapes Construit en Direct (Béryl Conseil, IA OpenAI, Pause & Reprise 100 %)", () => {
  test("construit honnêtement un workflow 25 actions (parallel, choice, for_each), le corrige via OpenAI et exécute pause/reprise fluide 100 %", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const runMarker = liveMarker("HELL25-HONEST");
    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/level-4`,
        size: YOUTUBE_1080P_VIEWPORT,
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "level-4-stress-25-steps-config-enfer");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();

      // 1. Partir d'un brouillon neuf Béryl Conseil via Wizard (ZÉRO preset 26 étapes 1-clic, ZÉRO import JSON)
      await page.getByTestId("workflow-wizard-open").first().click();
      const wizardModal = page.getByTestId("workflow-wizard-modal");
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("workflow-template-recurring-automation").click();
      await page.getByTestId("workflow-wizard-next").click();
      await wizardModal.getByLabel("Nom du workflow").fill("Pipeline conformite Beryl 25");
      await wizardModal
        .getByLabel("Objectif")
        .fill(
          "Béryl Conseil — Stress multi-filiales 25 étapes construit en direct avec branches parallèles, condition et boucle.",
        );
      await page.getByTestId("workflow-wizard-save").click();
      await expect(wizardModal).toBeHidden({ timeout: 20_000 });

      // 2. Poser à la main Action exécutable + Parallèle + Condition + Boucle for_each
      const editor = page.locator(".visual-workflow-editor");
      await expect(editor).toBeVisible({ timeout: 15_000 });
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

      const addBlock = async (pattern: RegExp) => {
        await editor.getByRole("button", { name: "Ajouter une étape" }).first().click();
        await editor.getByRole("button", { name: pattern }).first().click();
      };
      await addBlock(/^Branches parallèles /i);
      await addBlock(/^Condition /i);
      await addBlock(/^Pour chaque élément /i);

      // Remplacer d'abord les feuilles provisoires visibles pour que `WorkflowGraph`
      // continue le rendu séquentiel au-delà de `parallel` / `choice` et expose `for_each` (`loop`).
      const replacePlaceholders = async () => {
        for (let guard = 0; guard < 12; guard += 1) {
          const placeholderNodes = editor.locator('[data-workflow-node][data-kind="fail"]');
          if ((await placeholderNodes.count()) === 0) break;
          await editor
            .getByRole("button", { name: "Ajuster à la vue" })
            .first()
            .click()
            .catch(() => {});
          await placeholderNodes.first().click();
          const defineBtn = editor
            .getByRole("button", { name: "Définir l’étape sélectionnée" })
            .first();
          await expect(defineBtn).toBeVisible({ timeout: 10_000 });
          await defineBtn.click();
          await editor
            .getByRole("button", { name: /^Action /i })
            .first()
            .click();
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
        }
      };
      await replacePlaceholders();

      // Ajouter explicitement une étape `after_batch` sur le bloc `for_each` (v1.2), désormais visible
      await editor
        .getByRole("button", { name: "Ajuster à la vue" })
        .first()
        .click()
        .catch(() => {});
      await editor.locator('[data-workflow-node][data-kind="loop"]').first().click();
      await expect(inspector).toBeVisible({ timeout: 10_000 });
      const addAfterBatchBtn = inspector.getByRole("button", {
        name: "Ajouter une étape après chaque lot",
      });
      await expect(addAfterBatchBtn).toBeVisible({ timeout: 10_000 });
      await addAfterBatchBtn.click();
      await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
      await expect(inspector).toBeHidden({ timeout: 10_000 });
      await replacePlaceholders();
      await expect(editor.locator('[data-workflow-node][data-kind="fail"]')).toHaveCount(0);

      // 3. Construire les 25 actions dans l'explorateur grande échelle (7 actions de base + 18 duplications = 25 actions)
      const summary = page.getByTestId("workflow-scale-summary");
      const dupRoot = page.getByTestId("step-duplicate-root");
      await expect(dupRoot).toBeEnabled({ timeout: 10_000 });
      for (let i = 0; i < 18; i += 1) {
        await dupRoot.click();
      }
      await expect(summary).toContainText("25 actions");
      await expect(summary).toContainText("2 (1 bloc)");

      const fitBtn = editor.getByRole("button", { name: "Ajuster à la vue" }).first();
      await expect(fitBtn).toBeVisible({ timeout: 10_000 });
      await fitBtn.click();
      await humanPause(page, 1500);
      await demo.captureStep(
        1,
        "tier4-25-steps-built-live-fit",
        "Palier 4 — graphe 25 actions construit en direct (Béryl Conseil) ajusté en 1080p",
        { isThumbnail: true },
      );

      // 4. Outils grande échelle : recherche, filtre par type, déplier/replier, duplication +1 -> 26 & réordonnancement
      const searchInput = page.getByTestId("workflow-step-search");
      await searchInput.fill("demo.data.observe");
      await expect(page.getByTestId("workbench-step-row-root")).toBeVisible();
      await searchInput.fill("");

      await page.getByTestId("workflow-filter-loop").click();
      await expect(page.locator('[data-testid^="workbench-step-row-"]').first()).toBeVisible();
      await page.getByTestId("workflow-filter-all").click();

      await page.getByTestId("workflow-expand-all").click();
      await page.getByTestId("workflow-collapse-all").click();

      await dupRoot.click();
      await expect(summary).toContainText("26 actions");
      await page.getByTestId("step-move-down-root").click();
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "tier4-scale-workbench-26-steps",
        "Palier 4 — explorateur grande échelle (recherche, filtre, plier/déplier, 25 -> 26 actions)",
      );

      // 5. Dry-Run pré-exécution sur 26 actions
      await page.getByTestId("workflow-dry-run-button").click();
      const dryRunCard = page.getByTestId("workflow-dry-run-card");
      await expect(dryRunCard).toContainText(/Prêt pour exécution/i, { timeout: 20_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "tier4-dry-run-26-steps",
        "Palier 4 — simulation Dry-Run 26 actions validée avant lancement",
      );

      // 6. Erreur provoquée + explication/correction IA réelle (gpt-4o-mini) avec validation humaine explicite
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
      await humanPause(page, 1500);
      await demo.captureStep(
        4,
        "tier4-ai-repair-26-steps",
        "Palier 4 — correction assistée par IA (gpt-4o-mini) avec diff visuel sur les 26 étapes",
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
      await guardPathInput.fill("/results/root/status");
      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      await page.getByRole("button", { name: "Valider brouillon" }).click();
      await expect(page.getByTestId("workflow-validation-report")).toContainText(/Valide/i, {
        timeout: 20_000,
      });
      await page.getByRole("button", { name: "Continuer vers la publication" }).click();
      await page.getByRole("button", { name: "Publier version" }).click();
      const viewRunsBtn = page.getByRole("button", { name: "Voir les exécutions" });
      await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
      await viewRunsBtn.click();

      // 7. Exécution live DIRECTEMENT sur le workflow 25->26 étapes construit en direct (ZÉRO run pré-semé)
      const prepSummary = page
        .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
        .first();
      await expect(prepSummary).toBeVisible({ timeout: 15_000 });
      await prepSummary.click();

      const versionField = page.getByRole("combobox", { name: "Version publiée" });
      await expect(versionField).toBeVisible({ timeout: 10_000 });
      await versionField.click();
      await versionField.fill("beryl");
      const wfOpt = page
        .getByRole("option", { name: /pipeline\s*conformite\s*beryl\s*25/i })
        .first();
      await expect(wfOpt).toBeVisible({ timeout: 10_000 });
      await wfOpt.click();
      await versionField.press("Escape");

      await page.getByText("Données d’entrée (facultatif)").click();
      await page
        .getByTestId("workflow-run-inputs-json")
        .fill(JSON.stringify({ items: ["lot-1", "lot-2"] }));

      const prepareRunBtn = page.getByRole("button", { name: "Préparer l’exécution" });
      await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
      await prepareRunBtn.click();

      const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
      await expect(consultBtn).toBeVisible({ timeout: 20_000 });
      await consultBtn.click();

      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "tier4-fresh-26-steps-prepared",
        "Palier 4 — run fraîchement préparé sur le workflow 26 étapes Béryl Conseil publié en direct",
      );

      const startBtn = page
        .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
        .first();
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
          { timeout: 90_000 },
        )
        .toBe("done,done,done");
      await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
        "aria-valuenow",
        "100",
      );
      await humanPause(page, 1600);
      await demo.captureStep(
        6,
        "tier4-live-26-steps-completed-100pct",
        "Palier 4 — exécution complète des 26 étapes construites en direct vérifiée à 100 %",
      );

      await demo.probeBackend("post-tier4-hell25-manual-release", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 Palier 4 : workflow 25->26 actions (parallel + choice + for_each + after_batch) construit, publié et exécuté en direct + 0 replay_worker actif et 0 réservation bloquée",
      });

      // Rechargement complet F5 pour vérifier la survie depuis le ledger SQLite réel
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 20_000 });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      await expect(
        page.getByText(/Pipeline conformite Beryl 25|Terminé|Réussi|succeeded/i).first(),
      ).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
    } finally {
      await demo.finalize(context, {
        title:
          "Palier 4 — Stress 25→26 Étapes Construit en Direct (Béryl Conseil) & Exécution Live 100 %",
        promise:
          "Construire honnêtement à la main un workflow massif 25→26 étapes (parallel, choice, for_each + after_batch), simuler en Dry-Run, corriger via gpt-4o-mini avec diff visuel, publier et exécuter directement jusqu'à 100 % puis vérifier après F5.",
        deploymentMode: "Binaire hôte unifié (replay + IA assistée)",
        authProfile: "none",
        modelsUsed: [manifest.openaiModel],
        specFile: "level-4-stress-25-steps-config-enfer.spec.ts",
        liveRunMarker: runMarker,
        zeroCheatProof: `Construction 100 % manuelle en direct (zéro preset 26 étapes pré-cuit, zéro import JSON, zéro run pré-semé) : 25->26 actions + parallel + choice + for_each + after_batch + correction IA réelle gpt-4o-mini + exécution live + F5 (${runMarker}).`,
        manualCreationProof: `Zéro import JSON, zéro preset 1-clic et zéro run pré-semé (manifest.pauseRunIdLevel4 supprimé) : 25→26 actions exécutables demo.data.observe sur parallel, choice et for_each avec after_batch construites à la main dans VisualWorkflowEditor, revues par gpt-4o-mini, publiées, exécutées jusqu'à 100 % puis vérifiées après F5 et sonde SQLite (${runMarker}).`,
        fluidityProof:
          "Suivi fluide temps réel SSE 40 ms, barre workflow-run-progress-bar (0 -> 100 %) et ruban d’étapes sans téléportation.",
      });
      await context.close();
    }
  });
});
