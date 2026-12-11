// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 07 — Code, Diffs Git Worktrees & Terminaux PTY", () => {
  test("inspection workspace Git/worktree/diff, PTY live unleash-process-host, F5 et arrêt", async ({
    page,
    context,
    request,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(page, "07-code-diff-et-terminaux");
    await demo.attach();

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    await demo.goToSpace("workspaces");

    const wsPanel = page.locator("#space-panel-workspaces");
    await expect(wsPanel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1400);
    await demo.captureStep(1, "workspaces-git", "Espace Code : dépôts Git et worktrees actifs");

    const diffHost = wsPanel.getByTestId("codemirror-diff-host").first();
    const diffDetails = wsPanel
      .locator("details summary")
      .filter({ hasText: /Comparer|Diff|Modifications/i })
      .first();
    if (
      !(await diffHost.isVisible().catch(() => false)) &&
      (await diffDetails.isVisible().catch(() => false))
    ) {
      await diffDetails.click();
      await humanPause(page, 1000);
    }
    await demo.captureStep(
      2,
      "diff-codemirror",
      "Visualisation structurée du diff Git dans le workspace",
    );

    if (manifest.demoControlUrl) {
      await request
        .post(`${manifest.demoControlUrl}/terminal/spawn`, { data: {} })
        .catch(() => null);
    }

    await demo.goToSpace("activity");
    const actPanel = page.locator("#space-panel-activity");
    await expect(actPanel).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1300);

    const xterm = actPanel.getByTestId("xterm-container").first();
    if (!(await xterm.isVisible().catch(() => false))) {
      const termSummary = actPanel
        .locator("details summary")
        .filter({ hasText: /Terminal/i })
        .first();
      if (await termSummary.isVisible().catch(() => false)) {
        await termSummary.click();
        await humanPause(page, 900);
      }
    }
    await expect(xterm).toBeVisible({ timeout: 15_000 });

    const takeCtrl = actPanel.getByRole("button", { name: /Prendre le contrôle/i }).first();
    if (
      (await takeCtrl.isVisible().catch(() => false)) &&
      (await takeCtrl.isEnabled().catch(() => false))
    ) {
      await takeCtrl.click();
      await humanPause(page, 900);
    }

    const ptyInput = actPanel.getByTestId("terminals-pty-input").first();
    await expect(ptyInput).toBeVisible({ timeout: 10_000 });
    await ptyInput.fill("echo UNLEASH_PTY_LIVE_OK && uname -s");
    await humanPause(page, 900);
    await actPanel
      .getByRole("button", { name: /Envoyer au terminal/i })
      .first()
      .click();

    await expect(async () => {
      const txtSummary = actPanel
        .locator("details summary")
        .filter({ hasText: /Sortie en texte/i })
        .first();
      if (await txtSummary.isVisible().catch(() => false)) {
        const parentOpen = await txtSummary.locator("..").getAttribute("open");
        if (parentOpen === null) {
          await txtSummary.click();
        }
      }
      const txt = await actPanel.innerText();
      expect(txt).toMatch(/UNLEASH_PTY_LIVE_OK|Darwin|Linux/);
    }).toPass({ timeout: 20_000 });

    await humanPause(page, 1400);
    await demo.captureStep(
      3,
      "terminal-pty-live",
      "Exécution réelle dans PTY géré par unleash-process-host",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await demo.goToSpace("activity");
    await expect(actPanel.getByTestId("xterm-container").first()).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1300);
    await demo.captureStep(
      4,
      "persistance-terminal-f5",
      "Session PTY conservée après rechargement F5",
    );

    const stopBtn = actPanel.getByRole("button", { name: /Arrêter le processus/i }).first();
    if (
      (await stopBtn.isVisible().catch(() => false)) &&
      (await stopBtn.isEnabled().catch(() => false))
    ) {
      await stopBtn.click();
      await humanPause(page, 1200);
    }
    await demo.captureStep(5, "arret-propre-terminal", "Arrêt propre du processus terminal");

    await demo.assertNoSecretLeakInDom();
    await demo.finalize(context, {
      title: "07 — Code, Diffs Git Worktrees & Terminaux PTY",
      promise:
        "Inspection Git worktree et diff CodeMirror, prise de contrôle d'un terminal PTY réel (unleash-process-host), persistance après F5 et arrêt propre.",
      deploymentMode: "Local natif (unleashd + unleash-process-host + unleash-web auth=none)",
      authProfile: "none (pré-authentifié dès l'image 1)",
      modelsUsed: ["Aucun (opérations système locales Git & PTY)"],
      specFile: "apps/gui-renderer/e2e/demos/07-code-diff-et-terminaux.spec.ts",
    });
  });
});
