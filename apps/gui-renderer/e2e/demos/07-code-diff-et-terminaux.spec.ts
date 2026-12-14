// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 07 — Code, Diffs Git Worktrees & Terminaux PTY", () => {
  test("workspaces et diffs CodeMirror ShadowDOM sous STRICT_CSP, commande PTY live, persistance F5 et arrêt propre jusqu'à Arrêté", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-07`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "07-code-diff-et-terminaux");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. Espaces de travail & Worktree Git peuplé
      await demo.goToSpace("workspaces");
      const techDetails = page
        .locator("#space-panel-workspaces summary")
        .filter({ hasText: "Détails techniques" })
        .first();
      if (await techDetails.isVisible().catch(() => false)) {
        await techDetails.click();
      }
      await expect(
        page
          .locator("#space-panel-workspaces")
          .getByText(/feat\/budget-guardrails|finops-atlas|budget_policy|git_worktree/i)
          .locator("visible=true")
          .first(),
      ).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "workspaces-populated",
        "Espaces de travail Git worktree et snapshot actifs",
      );

      // 2. Panneau Diff (CodeMirror MergeView encapsulé en ShadowRoot sous STRICT_CSP)
      const diffPanel = page.getByTestId("codemirror-diff-host");
      await expect(diffPanel).toBeVisible({ timeout: 15_000 });
      await diffPanel.scrollIntoViewIfNeeded();
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "codemirror-diff-strict-csp",
        "Diff Git Worktree CodeMirror encapsulé sans violation CSP",
      );

      // 3. Espace Activité et terminaux (`unleash-process-host` PTY réel)
      await demo.goToSpace("activity");
      const ptyInput = page.getByTestId("terminals-pty-input");
      await expect(ptyInput).toBeVisible({ timeout: 15_000 });

      const acquireBtn = page.getByRole("button", { name: "Prendre le contrôle" });
      if (await acquireBtn.isVisible().catch(() => false)) {
        await acquireBtn.click();
        await expect(ptyInput).toBeEnabled({ timeout: 15_000 });
      }
      await expect(ptyInput).toBeEnabled({ timeout: 15_000 });

      await ptyInput.fill('echo "OVPT_PTY_DEMO_OK" && uname -s');
      await page.getByRole("button", { name: /Envoyer au terminal/i }).click();

      const historySummary = page.locator("summary", { hasText: "Historique du terminal" });
      await expect(historySummary).toBeVisible({ timeout: 10_000 });
      const historyOpen = await historySummary.evaluate(
        (el) => el.closest("details")?.hasAttribute("open") ?? false,
      );
      if (!historyOpen) {
        await historySummary.click();
      }
      await expect(page.getByText(/OVPT_PTY_DEMO_OK/).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "pty-command-executed",
        "Exécution PTY réelle dans unleash-process-host",
      );

      // 4. Persistance de la sortie PTY après F5
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("activity");
      const historySummaryAfter = page.locator("summary", { hasText: "Historique du terminal" });
      await expect(historySummaryAfter).toBeVisible({ timeout: 15_000 });
      const openAfter = await historySummaryAfter.evaluate(
        (el) => el.closest("details")?.hasAttribute("open") ?? false,
      );
      if (!openAfter) {
        await historySummaryAfter.click();
      }
      await expect(page.getByText(/OVPT_PTY_DEMO_OK/).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        4,
        "pty-persisted-after-f5",
        "Journal durable PTY conservé après rechargement F5",
      );

      // 5. Arrêt propre du processus & vérification de la transition vers `Terminé`
      const stopBtn = page.getByRole("button", { name: "Arrêter le processus" });
      await expect(stopBtn).toBeEnabled({ timeout: 10_000 });
      await stopBtn.click();
      await expect(page.getByText(/Terminé|Arrêté|stopped|exited/i).first()).toBeVisible({
        timeout: 20_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        5,
        "pty-process-stopped",
        "Processus PTY arrêté proprement (état Terminé confirmé)",
      );

      await demo.finalize(context, {
        title: "07 — Code, Diffs Git Worktrees & Terminaux PTY",
        promise:
          "Consultation des worktrees et diffs Git CodeMirror conformes STRICT_CSP, pilotage interactif d'un terminal PTY réel (unleash-process-host), persistance F5 et arrêt propre jusqu'à l'état Arrêté.",
        deploymentMode: "Local natif (unleashd + unleash-process-host)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "07-code-diff-et-terminaux.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
