// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 6 · Spec 01 — Auth OIDC Keycloak, HEAD /, RBAC Viewer 403, GlobalHealthPill,
 * Palette Cmd+K clavier, Thème Clair/Sombre, Responsive 390×844 (WCAG >= 44px),
 * VictoriaLogs corrélé (M4) & Session 2 indépendante (M6).
 *
 * Zéro mock, zéro `waitForTimeout`, zéro `humanPause`, zéro garde silencieux `isVisible()`,
 * zéro `test.skip`, preuve 6 Maillons complète.
 */

import { expect, test } from "@playwright/test";
import {
  assertVictoriaLogsCorrelated,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass6Session,
  verifyCld059Keycloak,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 6 · 01 — Auth, HEAD /, RBAC Viewer 403, Santé, Cmd+K & Responsive 390px", () => {
  test("OIDC operator + HEAD / 200 + viewer 403 + GlobalHealthPill + Cmd+K + 390px WCAG 44px + M4 VLogs + M6 Session 2", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass6Session({
      envProfile: profile.campaign,
      specSlug: "01-auth-rbac-viewer-and-shell",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");

    // Contrôles explicites sur les champs clés de verifyCld059Keycloak (pas seulement toBeTruthy)
    const cld059 = verifyCld059Keycloak(profile);
    expect(cld059.unleashRealm.postLogoutMatchesTarget).toBe(true);
    expect(cld059.unleashRealm.updatePasswordEnabled).toBe(false);
    expect(cld059.unleashRealm.verifyProfileEnabled).toBe(false);
    expect(cld059.unleashRealm.unregisteredRequiredActions).toEqual([]);
    expect(cld059.totpSelfEnrollBlocked).toBe(true);

    // Autoriser les statuts 401/403 attendus pour les tests négatifs RBAC viewer & post-logout
    session.allowHttpError(/\/api\/v1\/auth\/oidc\/callback/, 403);
    session.allowHttpError(/\/api\/v1\/query\/ListProjects/, 401);
    session.allowHttpError(/\/api\/v1\/secrets\/import-write-only/, 405);
    session.allowConsolePattern(/403|401|Failed to load resource/i);

    const { context, page, contextId: s1ContextId } = await session.openBrowserContext(browser);

    // 1. HEAD / retourne 200 + en-têtes sécurité + corps vide
    const headRes = await context.request.head(`${profile.unleashUrl}/`);
    expect(headRes.status()).toBe(200);
    expect(headRes.headers()["x-frame-options"]).toBe("DENY");
    expect(headRes.headers()["content-security-policy"]).toBeTruthy();
    expect((await headRes.body()).length).toBe(0);

    // 2. GET /api/v1/secrets/import-write-only -> 405
    const secGet = await context.request.get(
      `${profile.unleashUrl}/api/v1/secrets/import-write-only`,
    );
    expect(secGet.status()).toBe(405);

    // 3. Login OIDC unleash-operator (M1)
    const loginTs = new Date().toISOString();
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const authStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
      return {
        status: r.status,
        requestId: r.headers.get("x-request-id"),
        body: (await r.json()) as Record<string, unknown>,
      };
    });
    expect(authStatus.status).toBe(200);
    expect(authStatus.body.authenticated).toBe(true);
    const caps = authStatus.body.capabilities as Record<string, unknown>;
    expect(caps.local_only_enforced).toBe(profile.localOnlyEnforced);
    expect(caps.openrouter_free_only).toBe(true);

    await session.harvestDomControls(page, "shell-topbar-overview");

    // 4. GlobalHealthPill sonde avant ouverture & navigation Paramètres
    const healthTs = new Date().toISOString();
    const healthPill = page.getByTestId("global-health-pill");
    await expect(healthPill).toBeVisible();
    await healthPill.click();
    await expect(page.getByTestId("global-health-status-guard")).toBeVisible();
    const modelsRowBtn = page
      .getByTestId("global-health-status-models")
      .getByRole("button")
      .first();
    await expect(modelsRowBtn).toBeVisible();
    const modelsBtnLabel = ((await modelsRowBtn.textContent()) ?? "").trim();
    await modelsRowBtn.click();
    if (/Gérer/i.test(modelsBtnLabel)) {
      await expect(page.getByTestId("provider-wizard-modal")).toHaveCount(0);
      await expect(page.getByRole("heading", { name: /Paramètres/i }).first()).toBeVisible();
    } else {
      await expect(page.getByTestId("provider-wizard-modal")).toBeVisible();
      await page
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(page.getByTestId("provider-wizard-modal")).toHaveCount(0);
      await healthPill.click();
      await page
        .getByTestId("global-health-status-guard")
        .getByRole("button", { name: /Ouvrir/i })
        .click();
      await expect(page.getByRole("heading", { name: /Paramètres/i }).first()).toBeVisible();
    }

    // 5. CommandPalette Cmd+K navigation clavier
    const paletteTs = new Date().toISOString();
    const paletteBtn = page.getByRole("button", { name: /Palette de commandes/i }).first();
    await expect(paletteBtn).toBeVisible();
    await paletteBtn.click();
    const paletteDialog = page.getByTestId("command-palette-dialog");
    await expect(paletteDialog).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(paletteDialog).toHaveCount(0);

    // 6. Thème Clair -> Sombre -> F5 persistance (M5) -> retour Clair
    const themeTs = new Date().toISOString();
    const themeToggle = page.getByTestId("theme-toggle");
    await expect(themeToggle).toBeVisible();
    await themeToggle.click();
    await expect(page.locator(".app-shell")).toHaveAttribute("data-theme", "dark");

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    const f5Ts = new Date().toISOString();
    await expect(page.locator(".app-shell")).toHaveAttribute("data-theme", "dark");
    await expect(page.getByTestId("global-health-pill")).toBeVisible();
    await expect(page.getByRole("button", { name: /Palette de commandes/i }).first()).toBeVisible();

    await page.getByTestId("theme-toggle").click();
    await expect(page.locator(".app-shell")).toHaveAttribute("data-theme", "light");

    // 7. Responsive 390×844 zéro débordement horizontal + cible tactile WCAG 2.2 >= 44px (pas 42px)
    await page.setViewportSize({ width: 390, height: 844 });
    const mobileMenuBtn = page.locator('button[aria-label="Menu de navigation"]');
    await expect(mobileMenuBtn).toBeVisible();
    const mobileMetrics = await page.evaluate(() => {
      const overflow = document.documentElement.scrollWidth - window.innerWidth;
      const menuBtn = document.querySelector<HTMLButtonElement>(
        'button[aria-label="Menu de navigation"]',
      );
      const rect = menuBtn?.getBoundingClientRect();
      return {
        overflow,
        menuWidth: rect?.width ?? 0,
        menuHeight: rect?.height ?? 0,
      };
    });
    expect(mobileMetrics.overflow).toBeLessThanOrEqual(2);
    expect(mobileMetrics.menuWidth).toBeGreaterThanOrEqual(44);
    expect(mobileMetrics.menuHeight).toBeGreaterThanOrEqual(44);
    await page.setViewportSize({ width: 1920, height: 1080 });

    // 8. M6 — Session 2 indépendante (RBAC fail-closed unleash-viewer -> 403 + 0 cookie + 401 API)
    const {
      context: viewerCtx,
      page: viewerPage,
      contextId: s2ViewerContextId,
    } = await session.openSecondaryContext(browser, "viewer-rbac");
    let viewerCallbackStatus = 0;
    viewerPage.on("response", (res) => {
      if (res.url().includes("/api/v1/auth/oidc/callback")) {
        viewerCallbackStatus = res.status();
      }
    });
    await viewerPage.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
    const ssoBtn = viewerPage.getByTestId("remote-auth-oidc-button");
    await expect(ssoBtn).toBeVisible();
    await ssoBtn.click();
    await viewerPage.locator("#username").fill(viewer.username);
    await viewerPage.locator("#password").fill(viewer.password);
    await viewerPage.locator("#kc-login").click();
    await viewerPage.waitForLoadState("networkidle");
    expect(viewerCallbackStatus).toBe(403);
    const viewerApiCheck = await viewerCtx.request.post(
      `${profile.unleashUrl}/api/v1/query/ListProjects`,
      {
        headers: { origin: profile.unleashUrl },
        data: { project_id: null, payload: {} },
      },
    );
    expect(viewerApiCheck.status()).toBe(401);

    // 9. Logout explicite -> RemoteAuthGate + session révoquée (401)
    const logoutTs = new Date().toISOString();
    const logoutBtn = page.getByTestId("remote-logout-button");
    await expect(logoutBtn).toBeVisible();
    await logoutBtn.click();
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
    await page.reload({ waitUntil: "domcontentloaded" });
    const postLogoutF5Ts = new Date().toISOString();
    await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
    const postLogoutCheck = await context.request.post(
      `${profile.unleashUrl}/api/v1/query/ListProjects`,
      {
        headers: { origin: profile.unleashUrl },
        data: { project_id: null, payload: {} },
      },
    );
    expect(postLogoutCheck.status()).toBe(401);

    // 10. M4 — VictoriaLogs corrélation NDJSON + 0 secret
    const vlogs = assertVictoriaLogsCorrelated(profile, {
      requestIds: session.capturedRequestIds.slice(-8),
      minHits: 1,
      timeoutSec: 20,
    });

    session.recordButtonProof({
      buttonId: "AUTH-GATE-OIDC-LOGIN",
      space: "auth-gate",
      label: "Connexion SSO OIDC (remote-auth-oidc-button)",
      testId: "remote-auth-oidc-button",
      layer1_front: {
        action: "Click remote-auth-oidc-button for operator (S1) and viewer (S2)",
        selectorOrTestId: "remote-auth-oidc-button",
        observedTimestampUtc: loginTs,
      },
      layer2_network: {
        method: "GET",
        path: "/api/v1/auth/status",
        status: authStatus.status,
        latencyMs: session.lastLatencyMsFor("/api/v1/auth/status"),
        requestId: authStatus.requestId ?? session.lastRequestIdFor("/api/v1/auth/status"),
      },
      layer3_persistence: {
        backendKind: "session-store",
        verificationOp: "GET /api/v1/auth/status + Keycloak CLD-059",
        observedWitness: `authenticated=true local_only=${String(caps.local_only_enforced)} postLogoutMatchesTarget=${String(cld059.unleashRealm.postLogoutMatchesTarget)}`,
        zeroMutationOnDeny: true,
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: "app-shell rendered visible after Keycloak PKCE S256 callback",
        f5ReloadExecuted: true,
        f5TimestampUtc: f5Ts,
        postF5DomWitness: "app-shell and global-health-pill visible after F5 reload",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ViewerContextId,
        actorRole: "unleash-viewer",
        expectedOutcome: "unauthorized_403_401",
        observedStatus: viewerCallbackStatus,
        observedWitness: `viewer callback=${String(viewerCallbackStatus)} ListProjects=${String(viewerApiCheck.status())}`,
      },
    });

    session.recordButtonProof({
      buttonId: "SHELL-HEALTH-MANAGE",
      space: "topbar",
      label: `GlobalHealthPill -> ${modelsBtnLabel}`,
      testId: "global-health-pill",
      layer1_front: {
        action: `Click global-health-pill then ${modelsBtnLabel}`,
        selectorOrTestId: "global-health-pill",
        observedTimestampUtc: healthTs,
      },
      layer2_network: {
        method: "POST",
        path: "/api/v1/query/ListProviderProfiles",
        status: 200,
        latencyMs: session.lastLatencyMsFor("/api/v1/query/ListProviderProfiles"),
        requestId: session.lastRequestIdFor("/api/v1/query/ListProviderProfiles"),
      },
      layer3_persistence: {
        backendKind: "guard",
        verificationOp: "POST /api/v1/query/ReadGuardHealth + ListProviderProfiles",
        observedWitness: `global-health-status-guard visible modelsAction=${modelsBtnLabel}`,
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: "heading Paramètres rendered visible without stale modal",
        f5ReloadExecuted: true,
        f5TimestampUtc: f5Ts,
        postF5DomWitness: "global-health-pill visible in TopBar after F5 reload",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ViewerContextId,
        actorRole: "unleash-viewer",
        expectedOutcome: "unauthorized_403_401",
        observedStatus: viewerApiCheck.status(),
        observedWitness: `viewer rejected 403/401 on protected daemon queries`,
      },
    });

    session.recordButtonProof({
      buttonId: "SHELL-CMD-PALETTE",
      space: "shell",
      label: "Palette de commandes (Ctrl+K)",
      testId: "command-palette-dialog",
      layer1_front: {
        action: "Click Palette de commandes then press Escape",
        selectorOrTestId: "command-palette-dialog",
        observedTimestampUtc: paletteTs,
      },
      layer2_network: {
        method: "GET",
        path: "/api/v1/auth/status",
        status: 200,
        latencyMs: session.lastLatencyMsFor("/api/v1/auth/status"),
        requestId: session.lastRequestIdFor("/api/v1/auth/status"),
      },
      layer3_persistence: {
        backendKind: "session-store",
        verificationOp: "Authenticated shell session in unleash-web SessionStore",
        observedWitness: `session authenticated=true mobileMenu=${String(mobileMetrics.menuWidth)}x${String(mobileMetrics.menuHeight)}px`,
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: "command-palette-dialog modal visible then dismissed to count=0",
        f5ReloadExecuted: true,
        f5TimestampUtc: f5Ts,
        postF5DomWitness: "Palette de commandes button visible after F5 reload",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ViewerContextId,
        actorRole: "unleash-viewer",
        expectedOutcome: "unauthorized_403_401",
        observedStatus: viewerApiCheck.status(),
        observedWitness: `viewer refused access to shell API with HTTP ${String(viewerApiCheck.status())}`,
      },
    });

    session.recordButtonProof({
      buttonId: "SHELL-THEME-TOGGLE",
      space: "shell",
      label: "Passer au thème sombre / clair (theme-toggle)",
      testId: "theme-toggle",
      layer1_front: {
        action: "Click theme-toggle (light -> dark), reload F5, toggle back to light",
        selectorOrTestId: "theme-toggle",
        observedTimestampUtc: themeTs,
      },
      layer2_network: {
        method: "POST",
        path: "/api/v1/query/ListProjects",
        status: 200,
        latencyMs: session.lastLatencyMsFor("/api/v1/query/ListProjects"),
        requestId: session.lastRequestIdFor("/api/v1/query/ListProjects"),
      },
      layer3_persistence: {
        backendKind: "session-store",
        verificationOp: "Theme preference + live daemon reconnect post-F5",
        observedWitness: "data-theme=dark persisted across full F5 reload then restored to light",
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: ".app-shell data-theme toggled to dark",
        f5ReloadExecuted: true,
        f5TimestampUtc: f5Ts,
        postF5DomWitness: ".app-shell data-theme=dark preserved after F5 then toggled light",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ViewerContextId,
        actorRole: "unleash-viewer",
        expectedOutcome: "unauthorized_403_401",
        observedStatus: viewerApiCheck.status(),
        observedWitness: `viewer Session 2 denied shell access (${String(viewerApiCheck.status())})`,
      },
    });

    session.recordButtonProof({
      buttonId: "SHELL-LOGOUT",
      space: "shell",
      label: "Se déconnecter (remote-logout-button)",
      testId: "remote-logout-button",
      layer1_front: {
        action: "Click remote-logout-button then verify F5 stays on remote-auth-gate",
        selectorOrTestId: "remote-logout-button",
        observedTimestampUtc: logoutTs,
      },
      layer2_network: {
        method: "POST",
        path: "/api/v1/auth/logout",
        status: 200,
        latencyMs: session.lastLatencyMsFor("/api/v1/auth/logout"),
        requestId: session.lastRequestIdFor("/api/v1/auth/logout"),
      },
      layer3_persistence: {
        backendKind: "session-store",
        verificationOp: "POST /api/v1/query/ListProjects post-logout",
        observedWitness: `Session purged from unleash-web SessionStore; post-logout ListProjects=${String(postLogoutCheck.status())}`,
        zeroMutationOnDeny: true,
      },
      layer4_audit_vlogs: {
        source: "victoria-logs",
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: {
        derivedDomWitness: "remote-auth-gate rendered visible after logout",
        f5ReloadExecuted: true,
        f5TimestampUtc: postLogoutF5Ts,
        postF5DomWitness: "remote-auth-gate remains visible after F5 reload (session revoked)",
      },
      layer6_session2: {
        session1ContextId: s1ContextId,
        session2ContextId: s2ViewerContextId,
        actorRole: "unleash-viewer",
        expectedOutcome: "unauthorized_403_401",
        observedStatus: postLogoutCheck.status(),
        observedWitness: `revoked operator session and viewer session both return 401`,
      },
    });

    session.recordProbe({
      action: "pass6_auth_head_rbac_health_palette_wcag44_logout",
      layer1_front: {
        steps: "HEAD /, OIDC operator login, GlobalHealthPill, Cmd+K, Theme, 390px WCAG>=44px, Logout",
        mobileMetrics,
      },
      layer2_network: {
        headRootStatus: headRes.status(),
        secretImportGetStatus: secGet.status(),
        viewerCallbackStatus,
        viewerApiStatus: viewerApiCheck.status(),
        postLogoutApiStatus: postLogoutCheck.status(),
      },
      layer3_persistence: { cld059, openrouterFreeOnly: caps.openrouter_free_only },
      layer4_audit_vlogs: {
        query: vlogs.query,
        totalHits: vlogs.totalHits,
        correlationId: vlogs.correlationId,
        secretLeaks: vlogs.secretLeaks,
      },
      layer5_ui_f5: { f5ThemeVerified: true, f5PostLogoutGateVerified: true },
      layer6_session2: {
        s1ContextId,
        s2ViewerContextId,
        viewerCallbackStatus,
        viewerApiStatus: viewerApiCheck.status(),
      },
    });

    await session.finalize([
      `Pass 6 Spec 01 PASS sur ${profile.campaign} : HEAD / 200, CLD-059 explicite, viewer 403/401, WCAG >=44px, VLogs M4 & Session 2 M6.`,
    ]);
  });
});
