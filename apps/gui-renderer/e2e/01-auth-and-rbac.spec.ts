// SPDX-License-Identifier: Apache-2.0

import {
  clearCachedOperatorSession,
  fetchPageAuthStatus,
  getBaseUrl,
  getTestUser,
  loadOvtpOpsHandoff,
  loginViaOidc,
  waitForDaemonConnected,
} from "./helpers/auth";
import { expect, test } from "./helpers/strictFixture";

test.describe("01 — Authentification OIDC PKCE S256, RBAC et hygiène zéro secret", () => {
  test("écran de connexion non authentifié, bascule de thème et garde API 401", async ({
    page,
    strictGuard,
  }) => {
    const baseUrl = getBaseUrl();
    strictGuard.allowHttpError({ status: 401, urlPattern: /\/api\/v1\/query\/GetOverview/ });

    await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });

    await expect(page.getByTestId("remote-auth-gate")).toBeVisible();
    await expect(page.getByTestId("remote-auth-oidc-button")).toBeVisible();

    const status = await fetchPageAuthStatus(page);
    expect(status.authenticated).toBe(false);
    expect(status.auth_mode).toBe("oidc");

    // Vérifie la bascule de thème clair/sombre sur la porte de connexion.
    const themeToggle = page.getByTestId("remote-auth-theme-toggle");
    const themeBefore = await page.locator("html").getAttribute("data-theme");
    await themeToggle.click();
    const themeAfter = await page.locator("html").getAttribute("data-theme");
    expect(themeAfter).not.toBe(themeBefore);
    await themeToggle.click();

    // Un appel métier non authentifié doit échouer en 401 fail-closed.
    const unauthResp = await page.request.post(`${baseUrl}/api/v1/query/GetOverview`, {
      headers: { "Content-Type": "application/json", Origin: baseUrl },
      data: { project_id: null, payload: {} },
    });
    expect(unauthResp.status()).toBe(401);

    await strictGuard.assertSurfaceClean({ checkUuids: true, checkJargon: true });
    await strictGuard.assertZeroSecretsInBrowser();
  });

  test("connexion OIDC PKCE S256 unleash-operator, persistance F5 et zéro secret navigateur", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator", { freshLogin: true });

    await expect(page.getByTestId("connection-status-badge")).toBeVisible();
    await expect(page.getByTestId("remote-actor-badge")).toBeVisible();
    await expect(page.getByTestId("remote-logout-button")).toBeVisible();

    const auth = await fetchPageAuthStatus(page);
    expect(auth.authenticated).toBe(true);
    expect(auth.csrf_token).toBeTruthy();

    // Aucun sub OIDC brut, aucun UUID, aucun jargon, aucun secret/jeton dans le navigateur.
    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
      checkOverflow: true,
    });
    await strictGuard.assertZeroSecretsInBrowser([user.password]);

    // Persistance de la session HttpOnly après rechargement F5.
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitForDaemonConnected(page);
    await expect(page.locator("#space-tab-overview")).toBeVisible();
    await expect(page.getByTestId("remote-actor-badge")).toBeVisible();

    await strictGuard.assertSurfaceClean({
      forbiddenSub: user.id,
      checkUuids: true,
      checkJargon: true,
    });
    await strictGuard.assertZeroSecretsInBrowser([user.password]);
  });

  test("RBAC fail-closed : unleash-viewer reçoit une page HTML 403 sans cookie de session", async ({
    browser,
  }) => {
    const baseUrl = getBaseUrl();
    const viewer = getTestUser("unleash-viewer");
    const context = await browser.newContext({
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();

    try {
      const { callbackStatus } = await loginViaOidc(page, "unleash-viewer");
      expect(callbackStatus).toBe(403);

      const contentTypeHeader = await page.evaluate(() => document.contentType);
      expect(contentTypeHeader).toContain("text/html");

      const bodyText = await page.locator("body").innerText();
      expect(bodyText.length).toBeGreaterThan(20);
      expect(bodyText.includes(viewer.password)).toBe(false);

      const cookies = await context.cookies(baseUrl);
      expect(cookies.some((cookie) => cookie.name === "__Host-unleash_session")).toBe(false);

      // Retour à la racine : toujours non authentifié.
      await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("remote-auth-gate")).toBeVisible();
    } finally {
      await context.close();
    }
  });

  test("déconnexion complète (POST /api/v1/auth/logout) et révocation immédiate de session", async ({
    page,
    strictGuard,
  }) => {
    const { user } = await loginViaOidc(page, "unleash-operator", { freshLogin: true });

    const logoutButton = page.getByTestId("remote-logout-button");
    await expect(logoutButton).toBeVisible();
    await logoutButton.click();
    clearCachedOperatorSession();

    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
    await expect(page.getByTestId("oidc-end-session-notice")).toBeVisible();
    const endSessionLink = page.getByTestId("oidc-end-session-link");
    await expect(endSessionLink).toBeVisible();
    const href = await endSessionLink.getAttribute("href");
    const expectedIssuerPrefix = `${loadOvtpOpsHandoff().issuer}/`;
    expect(href?.startsWith(expectedIssuerPrefix)).toBe(true);
    expect(href?.includes("id_token_hint")).toBe(false);

    // Après déconnexion, /api/v1/auth/status doit confirmer authenticated: false.
    const status = await fetchPageAuthStatus(page);
    expect(status.authenticated).toBe(false);

    // Rechargement F5 : reste sur la porte de connexion.
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible();
    await strictGuard.assertZeroSecretsInBrowser([user.password]);
  });
});
