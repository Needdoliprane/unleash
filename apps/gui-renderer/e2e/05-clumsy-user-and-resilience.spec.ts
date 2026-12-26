// SPDX-License-Identifier: Apache-2.0

import { loginViaOidc, waitForDaemonConnected } from "./helpers/auth";
import { ensureE2eProjectExists, navigateToSpace } from "./helpers/navigation";
import { assertZeroHorizontalOverflow, expect, test } from "./helpers/strictFixture";

test.describe("05 — Utilisateur maladroit, résilience SSE, Back/Forward et responsive 0px overflow", () => {
  test("double-clic idempotent, validation formulaires vides, URL fournisseur invalide et F5 en plein wizard", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");
    await ensureE2eProjectExists(page);

    // 1) Double-clic rapide sur la bascule de thème et sur Actualiser la vue (0 crash, 0 doublon).
    await navigateToSpace(page, "overview");
    const themeToggle = page.getByTestId("theme-toggle");
    await themeToggle.dblclick();
    const refreshBtn = page.getByRole("button", { name: /Actualiser la vue/i });
    if (await refreshBtn.isVisible()) {
      await refreshBtn.dblclick();
    }

    // 2) Validation formulaire vide et URL fournisseur invalide dans Provider Setup Wizard.
    await navigateToSpace(page, "settings");
    await page.getByTestId("provider-wizard-open").click();
    const wizardModal = page.getByTestId("provider-wizard-modal");
    await expect(wizardModal).toBeVisible();

    await page.getByTestId("provider-preset-ollama").click();
    await page.getByTestId("provider-wizard-next").click();

    // Tente de valider avec nom vide + URL invalide.
    await page.getByTestId("provider-wizard-name").fill("");
    await page.getByTestId("provider-wizard-endpoint").fill("not-a-valid-url");
    await page.getByTestId("provider-wizard-test-detect").click();

    // L'assistant doit rester ouvert avec un message d'erreur clair (zéro crash).
    await expect(wizardModal).toBeVisible();
    const alertOrError = wizardModal.locator('[role="alert"], .field-error, .wizard-error').first();
    await expect(alertOrError).toBeVisible({ timeout: 10_000 });

    // 3) Rechargement F5 en plein milieu du wizard : état propre et cohérent, aucun orphelin.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await expect(page.getByTestId("provider-wizard-modal")).toBeHidden();

    // 4) Navigation navigateur Back / Forward entre plusieurs états d'URL dans la SPA (sans rejouer le callback OIDC consommé).
    await page.evaluate(() => {
      window.history.pushState({ space: "chat" }, "", "/#chat");
      window.history.pushState({ space: "workflows" }, "", "/#workflows");
      window.history.pushState({ space: "reports" }, "", "/#reports");
    });
    await navigateToSpace(page, "chat");
    await navigateToSpace(page, "workflows");
    await navigateToSpace(page, "reports");
    await page.goBack();
    await expect(page).toHaveURL(/#workflows$/);
    await page.goForward();
    await expect(page).toHaveURL(/#reports$/);
    await expect(page.getByTestId("connection-status-badge")).toBeVisible();

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });

  test("récupération automatique après coupure temporaire du flux SSE /api/v1/events", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");

    // Simule UNE coupure réseau transitoire réelle via CDP setOffline(true/false) (0 page.route / 0 mock).
    strictGuard.allowConsoleError(/Failed to fetch|ERR_FAILED|ERR_INTERNET_DISCONNECTED|network/i);

    await page.context().setOffline(true);
    await expect
      .poll(async () => page.evaluate(() => navigator.onLine), { timeout: 10_000 })
      .toBe(false);
    await page.context().setOffline(false);
    await expect
      .poll(async () => page.evaluate(() => navigator.onLine), { timeout: 10_000 })
      .toBe(true);

    // Déclenche une réouverture SSE (changement vers Activité et terminaux / Journal).
    await navigateToSpace(page, "activity");
    await waitForDaemonConnected(page, 25_000);

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });

  test("zéro débordement horizontal sur Desktop 1440×900, Tablet 768×1024 et Mobile 390×844", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator");

    const viewports = [
      { name: "desktop", width: 1440, height: 900 },
      { name: "tablet", width: 768, height: 1024 },
      { name: "mobile", width: 390, height: 844 },
    ] as const;

    const spacesToCheck = ["overview", "chat", "workflows", "activity", "settings"] as const;

    for (const vp of viewports) {
      await page.setViewportSize({ width: vp.width, height: vp.height });
      for (const spaceId of spacesToCheck) {
        await navigateToSpace(page, spaceId);
        await assertZeroHorizontalOverflow(page);
      }
    }

    // Restaure Desktop 1440×900 et vérifie l'absence totale de chevauchement dans la TopBar et d'erreurs.
    await page.setViewportSize({ width: 1440, height: 900 });
    await navigateToSpace(page, "overview");
    const workspaceBox = await page
      .getByRole("combobox", { name: "Espace de travail" })
      .boundingBox();
    const healthPillBox = await page.getByTestId("global-health-pill").boundingBox();
    if (workspaceBox && healthPillBox) {
      const sameRow =
        Math.min(workspaceBox.y + workspaceBox.height, healthPillBox.y + healthPillBox.height) >
        Math.max(workspaceBox.y, healthPillBox.y);
      if (sameRow) {
        expect(
          workspaceBox.x + workspaceBox.width,
          `Chevauchement TopBar détecté entre Espace de travail (right=${String(Math.round(workspaceBox.x + workspaceBox.width))}) et Pastille Santé (left=${String(Math.round(healthPillBox.x))})`,
        ).toBeLessThanOrEqual(healthPillBox.x + 1);
      }
    }
    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
  });
});
