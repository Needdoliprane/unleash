// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Auth OIDC Keycloak (CLD-059), Puce Utilisateur & Déconnexion SSO.
 * Sortie : <env>/auth/oidc-login-cld059-and-logout.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  verifyCld059Keycloak,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Auth OIDC CLD-059 & Déconnexion", () => {
  test("RemoteAuthGate, thème auth, SSO Keycloak CLD-059, HumanUserChip, déconnexion & reconnexion", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "auth",
      actionSlug: "oidc-login-cld059-and-logout",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    session.allowHttpError(/\/api\/v1\/(query|auth)\//, 401);

    const cld059 = verifyCld059Keycloak(profile);
    expect(cld059.unleashRealm.updatePasswordEnabled).toBe(true);
    expect(cld059.unleashRealm.verifyProfileEnabled).toBe(true);
    expect(cld059.unleashRealm.unregisteredRequiredActions).toEqual([]);
    expect(cld059.unleashRealm.postLogoutMatchesTarget).toBe(true);
    expect(cld059.totpSelfEnrollBlocked).toBe(true);

    const { page } = await session.openBrowserContext(browser);

    // 1. Vérifier RemoteAuthGate + bascule thème avant login SSO
    await page.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
    const authGate = page.getByTestId("remote-auth-gate");
    if (await authGate.isVisible({ timeout: 8_000 }).catch(() => false)) {
      await session.harvestDomInventory(page, "remote-auth-gate");
      const authThemeBtn = page.getByTestId("remote-auth-theme-toggle");
      if (await authThemeBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await authThemeBtn.click();
        await humanPause(page, 500);
        await authThemeBtn.click();
        await humanPause(page, 400);
      }
      await session.captureStep(
        "01-remote-auth-gate",
        "Écran d'authentification OIDC (RemoteAuthGate)",
      );
    }

    // 2. Connexion SSO Keycloak réelle
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await humanPause(page, 900);

    const authStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
      return {
        status: r.status,
        body: (await r.json()) as {
          authenticated: boolean;
          auth_mode: string;
          capabilities?: { local_only_enforced?: boolean };
        },
      };
    });
    expect(authStatus.status).toBe(200);
    expect(authStatus.body.authenticated).toBe(true);
    expect(authStatus.body.auth_mode).toBe("oidc");
    expect(Boolean(authStatus.body.capabilities?.local_only_enforced)).toBe(
      profile.localOnlyEnforced,
    );

    // 3. Ouvrir HumanUserChip popover & détails de session
    const actorBadge = page.getByTestId("remote-actor-badge");
    await expect(actorBadge).toBeVisible({ timeout: 10_000 });
    await actorBadge.click();
    await humanPause(page, 700);
    await session.captureStep(
      "02-oidc-connected-user-chip",
      `Session OIDC active (${operator.username}, local_only_enforced=${String(profile.localOnlyEnforced)})`,
      { isHeroThumbnail: true },
    );
    await actorBadge.click();

    // 4. Déconnexion SSO réelle + notice post-logout + révocation immédiate cookie
    const logoutBtn = page.getByTestId("remote-logout-button");
    await expect(logoutBtn).toBeVisible({ timeout: 10_000 });
    await logoutBtn.click();
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
    await expect(page.getByTestId("logout-propagation-notice")).toBeVisible({ timeout: 10_000 });
    const postLogoutStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/query/ListProjects", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ project_id: null, payload: {} }),
      });
      return r.status;
    });
    expect([401, 403]).toContain(postLogoutStatus);
    await humanPause(page, 700);
    await session.captureStep(
      "03-post-logout-revoked",
      "Déconnexion SSO & cookie immédiatement révoqué",
    );

    // 5. Reconnexion propre & F5
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "oidc_login_cld059_and_logout",
      layer1_front: `Login OIDC Keycloak (${operator.username}), HumanUserChip, Logout & Re-login`,
      layer2_backend_http_sse: {
        authMode: authStatus.body.auth_mode,
        localOnlyEnforced: Boolean(authStatus.body.capabilities?.local_only_enforced),
        postLogoutApiStatus: postLogoutStatus,
      },
      layer3_external_persistent: {
        cld059TotpBlocked: cld059.totpSelfEnrollBlocked,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { logoutNoticeVisible: true, reLoginConnected: true },
      layer5_persistence_f5_and_2nd_session: { f5ConnectedAfterReLogin: true },
    });

    await session.finalize([
      `OIDC CLD-059, HumanUserChip, déconnexion & révocation cookie vérifiés sur ${profile.campaign}.`,
    ]);
  });
});
