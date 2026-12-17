// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

async function setGuardMode(guardControlUrl: string, mode: string) {
  const res = await fetch(`${guardControlUrl}/guard/mode`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ mode }),
  });
  if (!res.ok) {
    throw new Error(`Guard control HTTP ${String(res.status)}`);
  }
}

test.describe("Palier 2 — Usage quotidien combiné (Pro conditionnel, dual-LLM, correction IA & GuardPort v1.1)", () => {
  test("combine preset Pro conditionnel, bascule OpenAI↔Anthropic, correction IA live et approbation GuardPort sans UUID brut", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const guardControlUrl = manifest.guardControlUrl;
    if (!guardControlUrl) {
      throw new Error("guardControlUrl requis dans DemoManifest");
    }
    const demo = new DemoSession(page, "level-2-intermediaire-quotidien");

    try {
      await setGuardMode(guardControlUrl, "allow");
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. Chargement preset Pro (condition choice + outil demo.data.observe)
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      const loadTier2Btn = page.getByTestId("tier-preset-load-tier-2-pro");
      await expect(loadTier2Btn).toBeEnabled({ timeout: 15_000 });
      await loadTier2Btn.click();

      const summary = page.getByTestId("workflow-scale-summary");
      await expect(summary).toBeVisible({ timeout: 15_000 });
      await expect(summary).toContainText("4 actions");
      await humanPause(page, 1000);
      await demo.captureStep(
        1,
        "tier2-pro-conditional-loaded",
        "Palier 2 Pro — workflow conditionnel (choice) & outil rapprochement",
      );

      // 2. Erreur volontaire sur le workflow + explication/correction IA réelle (gpt-4o-mini)
      const policySummary = page
        .locator("summary", { hasText: "Résultat attendu et politique du workflow" })
        .first();
      await expect(policySummary).toBeVisible({ timeout: 10_000 });
      await policySummary.click();
      await page.getByLabel("Appels aux modèles").selectOption("allowed_bounded");
      const guardPathInput = page.getByLabel(/Chemin|Champ observé/i).first();
      await guardPathInput.fill("chemin_invalide_sans_slash");

      const assistBtn = page.getByTestId("ai-logic-assist-trigger").first();
      await expect(assistBtn).toBeEnabled({ timeout: 10_000 });
      await assistBtn.click();

      const assistModal = page.getByTestId("ai-logic-assist-modal");
      await expect(assistModal).toBeVisible({ timeout: 10_000 });
      const analyzeAiBtn = assistModal.getByRole("button", { name: "Analyser avec l’IA" });
      await expect(analyzeAiBtn).toBeEnabled({ timeout: 10_000 });
      await analyzeAiBtn.click();

      await expect(assistModal.getByText("Proposition IA")).toBeVisible({ timeout: 60_000 });
      await expect(page.getByTestId("ai-logic-assist-diff")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "tier2-ai-assist-live-diff",
        "Palier 2 — correction assistée par IA (diff généré en direct par gpt-4o-mini)",
      );

      await page.getByTestId("ai-logic-assist-apply").click();
      await expect(assistModal).toBeHidden({ timeout: 10_000 });

      // Réaligne la borne et la politique déterministe pour validation & Dry-Run propres
      if (
        !(await page
          .getByLabel("Appels aux modèles")
          .isVisible()
          .catch(() => false))
      ) {
        await policySummary.click();
      }
      await page.getByLabel("Appels aux modèles").selectOption("forbidden");
      await guardPathInput.fill("/results/step_p4_audit");
      await page.getByTestId("workflow-dry-run-button").click();
      await expect(page.getByTestId("workflow-dry-run-card")).toContainText(
        /Prêt pour exécution/i,
        {
          timeout: 15_000,
        },
      );

      // 3. Bascule OpenAI <-> Anthropic dans le Chat
      await demo.goToSpace("chat");
      const quickTrigger = page.getByTestId("chat-quick-model-trigger");
      await quickTrigger.click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await modelDialog.getByTestId(`model-combobox-option-${manifest.anthropicModel}`).click();
      await expect(quickTrigger).toContainText(manifest.anthropicModel, { timeout: 10_000 });

      const composer = page.getByTestId("chat-composer-input");
      await composer.fill(
        "Donne en 1 phrase la différence entre une branche choice et une action outil sous Unleash.",
      );
      await page.getByTestId("chat-composer-send").click();
      const assistantReplies = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantReplies.last()).toBeVisible({ timeout: 65_000 });
      await expect(assistantReplies.last()).toContainText(/\S{15,}/, {
        timeout: 65_000,
      });
      await humanPause(page, 1000);
      await demo.captureStep(
        3,
        "tier2-dual-llm-anthropic",
        `Palier 2 — bascule vers Anthropic ${manifest.anthropicModel} en direct`,
      );

      // 4. Approbation humaine GuardPort v1.1 (UI 100 % humaine sans UUID brut) + persistance F5
      await setGuardMode(guardControlUrl, "require_approval");
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupSection = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(
        page.getByText(/Validation humaine requise|Approbation requise|approval_required/i).first(),
      ).toBeVisible({ timeout: 15_000 });

      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await page.getByRole("button", { name: /Actualiser les protections/i }).click();
      const approvalRegion = page.getByRole("region", { name: /File d'approbations/i });
      await expect(approvalRegion.getByText("Validation humaine requise").first()).toBeVisible({
        timeout: 15_000,
      });
      await expect(approvalRegion).not.toContainText("state:approval_required");
      await expect(approvalRegion).not.toContainText("not dispatched");

      await approvalRegion
        .getByRole("button", { name: /Examiner/i })
        .first()
        .click();
      await expect(page.getByTestId("approval-examine-panel")).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "tier2-guardport-human-ui",
        "Palier 2 — GuardPort v1.1 avec libellés humains et zéro UUID brut en façade",
      );

      await approvalRegion
        .getByLabel(/Motif décision approbation/i)
        .fill("Validation quotidienne Palier 2 conforme");
      await approvalRegion.getByRole("button", { name: /^Approuver$/i }).click();

      // Vérifier la reprise et la complétion côté Système & Sauvegardes
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupSummary = backupSection.getByTestId("selected-backup-summary");
      await expect(backupSummary).toContainText(/Validée|Complétée|Terminée/i, { timeout: 30_000 });
      await expect(backupSummary).not.toContainText("Approbation requise");

      // Contrôle persistance F5 après rechargement
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(
        page
          .getByRole("region", { name: "Sauvegardes et restauration" })
          .getByTestId("selected-backup-summary"),
      ).toContainText(/Validée|Complétée|Terminée/i, { timeout: 15_000 });
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      const persistedQueue = page.getByRole("region", { name: /File d'approbations/i });
      await expect(persistedQueue).toBeVisible({
        timeout: 15_000,
      });
      await expect(persistedQueue).not.toContainText("Validation humaine requise");
      await humanPause(page, 1000);
      await demo.captureStep(
        5,
        "tier2-reload-persisted",
        "Palier 2 — état d'approbation persisté après F5",
      );
      await demo.probeBackend("post-tier2-guardport-f5", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 Palier 2 après bascule Anthropic + approbation GuardPort + F5",
      });
    } finally {
      await setGuardMode(guardControlUrl, "allow").catch(() => {});
      await demo.finalize(context, {
        title: "Palier 2 — Usage quotidien combiné (Pro, Dual-LLM, IA Assist & GuardPort)",
        promise:
          "Enchaîner un workflow conditionnel Pro, une correction IA live (gpt-4o-mini), un switch Anthropic, une approbation humaine GuardPort v1.1 sans UUID brut et un rechargement F5.",
        deploymentMode: "Binaire hôte + GuardPort v1.1 actif",
        authProfile: "none",
        modelsUsed: [manifest.openaiModel, manifest.anthropicModel],
        specFile: "level-2-intermediaire-quotidien.spec.ts",
        manualCreationProof:
          "Parcours combiné quotidien : chargement explicite du preset produit Pro (choice) suivi de modification manuelle volontaire, correction réelle par OpenAI (gpt-4o-mini), bascule manuelle vers Anthropic Haiku dans le Chat, déclenchement et approbation humaine GuardPort v1.1 en direct, rechargement F5 et sonde SQLite. Pour la construction 100 % manuelle from-scratch de choice + parallel + for_each + after_batch sans preset, voir les Démos 03 et L04.",
      });
    }
  });
});
