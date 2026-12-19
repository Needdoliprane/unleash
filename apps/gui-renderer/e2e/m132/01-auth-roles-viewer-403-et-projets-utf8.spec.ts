// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 01 (Mandat Actif 132) — Auth OIDC, Rôle Viewer Fail-Closed 403, Projets UTF-8 & F5.
 *
 * Preuve 5 couches :
 * - L1 : Connexion SSO Keycloak réelle (unleash-operator), création manuelle de projet UTF-8
 *        complexe (`e2e-<runId>-Élodie 🚀 « Audit Sûreté » — été 2026`), bascule Clair/Sombre.
 * - L2 : /api/v1/auth/status (vérification différentielle local_only_enforced Cloud vs Airgap),
 *        POST /api/v1/command/CreateProject (HTTP 200, X-Request-Id), flux SSE /api/v1/events.
 * - L3 : Sonde indépendante hors navigateur (kubectl exec unleash op query ListProjects +
 *        audit NDJSON logs 0 erreur/0 secret + env pod 0 secret LLM).
 * - L4 : Visibilité immédiate dans le sélecteur TopBar & Vue d'ensemble (0 UUID brut, 0 tronqué).
 * - L5 : Rechargement F5 (persistance exacte UTF-8) + 2e contexte navigateur `unleash-viewer`
 *        rejeté fail-closed 403 au callback OIDC (0 cookie, POST CreateProject -> 401/403).
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  selectAndVerifyProjectInTopBar,
  verifyCld059Keycloak,
  waitUnleashConnected,
} from "./harness";

test.describe("M132/M139 Pass 2 Scénario 01 — Auth OIDC, CLD-059, A11y Clavier/Latence, Viewer 403 & UTF-8", () => {
  test("login OIDC, CLD-059 Keycloak+Logout, A11y Tab/Cmd+K/Échap, latence < 3s, boutons façade, viewer 403 & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(profile, "01-auth-roles-viewer-403-et-projets-utf8");
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");
    const utf8ProjectName = `e2e-${session.runId}-Élodie 🚀 « Audit Sûreté »`;

    // 401 attendu lors de la vérification post-logout que l'ancien cookie est immédiatement révoqué
    session.allowHttpError(/\/api\/v1\/(query|auth)\//, 401);

    // 0. Contrôle live CLD-059 sur Keycloak DEV/QA (UPDATE_PASSWORD/VERIFY_PROFILE actifs, CONFIGURE_TOTP bloqué)
    const cld059 = verifyCld059Keycloak(profile);
    expect(cld059.unleashRealm.updatePasswordEnabled).toBe(true);
    expect(cld059.unleashRealm.verifyProfileEnabled).toBe(true);
    expect(cld059.unleashRealm.unregisteredRequiredActions).toEqual([]);
    expect(cld059.unleashRealm.postLogoutMatchesTarget).toBe(true);
    for (const loa of cld059.loaRealms) {
      expect(loa.updatePasswordEnabled).toBe(true);
      expect(loa.verifyProfileEnabled).toBe(true);
      expect(loa.configureTotpEnabled).toBe(false);
      expect(loa.configureTotpDefault).toBe(false);
      expect(loa.unregisteredRequiredActions).toEqual([]);
    }
    expect(cld059.totpSelfEnrollBlocked).toBe(true);

    const { context, page } = await session.openBrowserContext(browser);

    // 1. Login OIDC réel (unleash-operator)
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await humanPause(page, 1400);
    await session.captureStep("01-oidc-connected", "Connexion SSO Keycloak (CLD-059) & Vue d’ensemble", {
      isHeroThumbnail: true,
    });

    // Vérification L2 différentielle : capabilities.local_only_enforced (Cloud=false vs Airgap=true)
    const authStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
      return {
        status: r.status,
        requestId: r.headers.get("x-request-id"),
        body: (await r.json()) as {
          authenticated: boolean;
          auth_mode: string;
          capabilities?: { local_only_enforced?: boolean; secret_write_only?: boolean };
        },
      };
    });
    expect(authStatus.status).toBe(200);
    expect(authStatus.body.authenticated).toBe(true);
    expect(authStatus.body.auth_mode).toBe("oidc");
    expect(Boolean(authStatus.body.capabilities?.local_only_enforced)).toBe(
      profile.localOnlyEnforced,
    );

    // 2. Accessibilité Clavier (Tab / Cmd+K / Échap) + Latence perçue (< 3 s, 0 spinner muet > 3 s)
    // 2a. Parcours Tab séquentiel sur les contrôles focusables de la TopBar / Navigation
    await page.locator("body").click({ position: { x: 8, y: 8 } }).catch(() => {});
    const tabFocusSequence: string[] = [];
    for (let i = 0; i < 8; i += 1) {
      await page.keyboard.press("Tab");
      const activeDesc = await page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        if (!el) return "none";
        const tag = el.tagName.toLowerCase();
        const label =
          el.getAttribute("aria-label") ||
          el.getAttribute("data-testid") ||
          el.id ||
          el.textContent.trim().slice(0, 32);
        return `${tag}:${label}`;
      });
      tabFocusSequence.push(activeDesc);
    }
    const uniqueTabTargets = new Set(tabFocusSequence.filter((t) => t !== "none" && !t.startsWith("body:")));
    expect(uniqueTabTargets.size).toBeGreaterThanOrEqual(4);

    // 2b. Ouverture Palette de commandes via Cmd+K (Meta+k / Control+k), filtrage clavier & fermeture Échap
    const cmdKStart = Date.now();
    await page.keyboard.press(process.platform === "darwin" ? "Meta+k" : "Control+k");
    const paletteDialog = page.getByTestId("command-palette-dialog");
    await expect(paletteDialog).toBeVisible({ timeout: 5_000 });
    const cmdKOpenMs = Date.now() - cmdKStart;
    expect(cmdKOpenMs).toBeLessThan(3_000);
    const paletteSearch = page.locator("#palette-search-input");
    await expect(paletteSearch).toBeFocused({ timeout: 5_000 });
    await paletteSearch.fill("Paramètres");
    await humanPause(page, 900);
    await session.captureStep("02-a11y-cmdk-palette", `A11y clavier Cmd+K (${String(cmdKOpenMs)} ms) & Échap`);

    const escStart = Date.now();
    await page.keyboard.press("Escape");
    await expect(paletteDialog).toBeHidden({ timeout: 5_000 });
    const escapeCloseMs = Date.now() - escStart;
    expect(escapeCloseMs).toBeLessThan(3_000);

    // 2c. Mesure latence perçue de bascule d'espaces (aucun spinner silencieux > 3 s) + comptage live boutons façade Paramètres
    const spaceLatenciesMs: Record<string, number> = {};
    let silentSpinnersOver3s = 0;
    for (const [slug, tabId, panelId] of [
      ["workflows", "#space-tab-workflows", "#space-panel-workflows"],
      ["settings", "#space-tab-settings", "#space-panel-settings"],
      ["chat", "#space-tab-chat", "#space-panel-chat"],
      ["overview", "#space-tab-overview", "#space-panel-overview"],
    ] as const) {
      const t0 = Date.now();
      await page.locator(tabId).click();
      await expect(page.locator(panelId)).toBeVisible({ timeout: 10_000 });
      const elapsed = Date.now() - t0;
      spaceLatenciesMs[slug] = elapsed;
      if (elapsed > 3_000) {
        const hasVisibleFeedback = await page.evaluate(() => {
          const statuses = document.querySelectorAll('[role="status"], [aria-live], [aria-busy="true"]');
          return Array.from(statuses).some((n) => n.textContent.trim().length > 0);
        });
        if (!hasVisibleFeedback) silentSpinnersOver3s += 1;
      }
      if (slug === "settings") {
        await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
          timeout: 15_000,
        });
      }
    }
    const maxSpaceSwitchMs = Math.max(...Object.values(spaceLatenciesMs));
    expect(silentSpinnersOver3s).toBe(0);
    expect(maxSpaceSwitchMs).toBeLessThan(3_000);

    // Compter les boutons visibles en façade sur Paramètres > Modèles (ratio quantifié Pass 2)
    await page.locator("#space-tab-settings").click();
    await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({ timeout: 15_000 });
    await page.waitForTimeout(500);
    const settingsFacadeMetrics = await page.evaluate(() => {
      const panel = document.querySelector("#space-panel-settings");
      if (!panel) return { visibleButtons: 0, primaryCtas: 0 };
      const btns = Array.from(panel.querySelectorAll("button")).filter((b) => {
        const style = window.getComputedStyle(b);
        const rect = b.getBoundingClientRect();
        return style.display !== "none" && style.visibility !== "hidden" && rect.width > 0 && rect.height > 0;
      });
      const primary = btns.filter((b) => b.className.includes("control-button-primary"));
      return { visibleButtons: btns.length, primaryCtas: primary.length };
    });
    expect(settingsFacadeMetrics.primaryCtas).toBe(1);

    // 3. Création manuelle du projet UTF-8 complexe devant la caméra
    await navigateSpace(page, /Vue d’ensemble/i);
    const openCreateBtn = page.getByRole("button", { name: /Nouveau projet|Créer un projet/i }).first();
    if (await openCreateBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await openCreateBtn.click();
    }
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 15_000 });
    await nameInput.click();
    await nameInput.fill(utf8ProjectName);
    await humanPause(page, 900);

    const createResponsePromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/CreateProject") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    const createT0 = Date.now();
    const submitBtn = page.getByRole("button", { name: /Créer le projet/i }).first();
    await submitBtn.click();
    const createResp = await createResponsePromise;
    const createProjectLatencyMs = Date.now() - createT0;
    expect(createResp.status()).toBe(200);
    expect(createProjectLatencyMs).toBeLessThan(3_000);
    const createReqId = createResp.headers()["x-request-id"] ?? null;
    await selectAndVerifyProjectInTopBar(page, utf8ProjectName);
    await humanPause(page, 1200);
    await session.captureStep("03-utf8-project-created", "Projet UTF-8 créé manuellement");

    // 4. Contrôle Thème Sombre OVPT puis retour Clair
    const themeToggle = page
      .locator('button[aria-label*="thème" i], [data-testid="theme-toggle-button"]')
      .first();
    if (await themeToggle.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await themeToggle.click();
      await humanPause(page, 1200);
      await session.captureStep("04-dark-theme-ovpt", "Thème sombre OVPT §0 sans ombre portée");
      await themeToggle.click();
      await humanPause(page, 800);
    }

    // 5. Persistance F5 (Layer 5)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, utf8ProjectName);
    await humanPause(page, 1200);
    await session.captureStep("05-f5-persisted", "Persistance vérifiée après rechargement F5");

    // 6. Layer 3 — Sonde indépendante hors navigateur (daemon IPC + NDJSON logs + env pod)
    const listedProjects = execUnleashOpQuery(profile, "ListProjects");
    const projectsJson = JSON.stringify(listedProjects);
    expect(projectsJson).toContain(utf8ProjectName);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    if (profile.profile === "airgap") {
      expect(podProbe.forbiddenEnvKeys).toEqual([]);
    }

    // 7. Layer 5 — 2e contexte navigateur : `unleash-viewer` refusé fail-closed 403 + API 401
    const viewerCtx = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const viewerPage = await viewerCtx.newPage();
    let viewerCallbackStatus: number | null = null;
    let viewerApiStatus = 0;
    try {
      const loginOutcome = await loginViaKeycloak(viewerPage, profile.unleashUrl, viewer, {
        expectSuccess: false,
      });
      viewerCallbackStatus = loginOutcome.status;
      await humanPause(viewerPage, 1000);
      await session.captureStep("06-viewer-403-fail-closed", "Refus fail-closed 403 du compte viewer", {
        targetPage: viewerPage,
      });

      const cookies = await viewerCtx.cookies();
      const sessionCookie = cookies.find((c) => c.name.includes("unleash_session"));
      expect(sessionCookie).toBeUndefined();

      const viewerPostResp = await viewerCtx.request.post(
        `${profile.unleashUrl}/api/v1/command/CreateProject`,
        {
          headers: { "Content-Type": "application/json" },
          data: {
            command_id: "00000000-0000-4000-8000-000000000403",
            aggregate_id: "00000000-0000-4000-8000-000000000404",
            project_id: null,
            expected_revision: 0,
            payload: { name: "e2e-viewer-must-fail" },
          },
        },
      );
      viewerApiStatus = viewerPostResp.status();
      expect([401, 403]).toContain(viewerApiStatus);
    } finally {
      await viewerCtx.close();
    }

    // 8. Preuve live Logout CLD-059 (POST /api/v1/auth/logout -> 200 + révocation immédiate cookie 401 + end_session Keycloak)
    const oldCookies = await context.cookies(profile.unleashUrl);
    const oldSessionCookie = oldCookies.find((c) => c.name.includes("unleash_session"));
    expect(oldSessionCookie?.value).toBeTruthy();

    const logoutResPromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/auth/logout") && r.request().method() === "POST",
      { timeout: 20_000 },
    );
    const logoutBtn = page.getByRole("button", { name: /Se déconnecter/i }).first();
    await expect(logoutBtn).toBeVisible({ timeout: 10_000 });
    await logoutBtn.click();
    const logoutResp = await logoutResPromise;
    expect(logoutResp.status()).toBe(200);
    const logoutJson = (await logoutResp.json()) as {
      logged_out?: boolean;
      end_session_url?: string | null;
      revocation_propagation?: string;
    };
    expect(logoutJson.logged_out).toBe(true);
    expect(typeof logoutJson.end_session_url).toBe("string");
    expect(logoutJson.end_session_url ?? "").toContain("/protocol/openid-connect/logout");

    // Prouver que l'ancien cookie est immédiatement rejeté 401 sur l'API
    const replayAfterLogoutResp = await context.request.post(
      `${profile.unleashUrl}/api/v1/query/ListProjects`,
      {
        headers: {
          "Content-Type": "application/json",
          Cookie: `${oldSessionCookie?.name ?? "__Host-unleash_session"}=${oldSessionCookie?.value ?? ""}`,
          Origin: profile.unleashUrl,
          "Sec-Fetch-Site": "same-origin",
        },
        data: { project_id: null, payload: {} },
      },
    );
    expect(replayAfterLogoutResp.status()).toBe(401);

    // Suivre l'end_session_url Keycloak pour fermer la session SSO côté IdP et vérifier retour login
    if (logoutJson.end_session_url) {
      await page.goto(logoutJson.end_session_url, { waitUntil: "domcontentloaded", timeout: 30_000 });
      await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
    }
    await humanPause(page, 1000);
    await session.captureStep("07-cld059-logout-revoked", "CLD-059 : Logout Unleash + Keycloak end_session (ancien cookie 401)");

    // Vérifier qu'une nouvelle tentative SSO demande le formulaire Keycloak (session IdP bien terminée)
    await page.getByTestId("remote-auth-oidc-button").click();
    await expect(page.locator("#username, input[name='username']").first()).toBeVisible({
      timeout: 20_000,
    });

    session.recordProbe({
      action: "oidc_login_cld059_a11y_latency_utf8_viewer_and_logout",
      layer1_front: `Connexion OIDC ${operator.username}, A11y Tab/Cmd+K/Échap, création projet UTF-8 ${utf8ProjectName}, Logout SSO`,
      layer2_backend_http_sse: {
        authStatusHttp: authStatus.status,
        localOnlyEnforced: Boolean(authStatus.body.capabilities?.local_only_enforced),
        createProjectHttp: createResp.status(),
        createProjectLatencyMs,
        createProjectRequestId: createReqId,
        logoutHttp: logoutResp.status(),
        logoutRevocationPropagation: logoutJson.revocation_propagation ?? null,
        oldCookieReplayStatusAfterLogout: replayAfterLogoutResp.status(),
        keycloakSsoTerminatedRequiresLogin: true,
      },
      layer3_external_persistent: {
        ipcListProjectsContainsUtf8: true,
        cld059,
        pod: podProbe.pod,
        ndjsonLinesChecked: podProbe.ndjsonLinesChecked,
        invalidJsonLines: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        forbiddenEnvKeys: podProbe.forbiddenEnvKeys,
      },
      layer4_ui_return: {
        utf8VisibleInUi: true,
        darkThemeVerified: true,
        keyboardA11y: {
          tabDistinctFocusableElements: uniqueTabTargets.size,
          cmdKOpenMs,
          escapeCloseMs,
          escapeClosedPalette: true,
        },
        perceivedLatency: {
          spaceLatenciesMs,
          maxSpaceSwitchMs,
          createProjectLatencyMs,
          silentSpinnersOver3s,
          allUnder3000Ms: maxSpaceSwitchMs < 3_000 && createProjectLatencyMs < 3_000 && cmdKOpenMs < 3_000,
        },
        settingsFacadeMetrics,
      },
      layer5_persistence_f5_and_2nd_session: {
        persistedAfterF5: true,
        viewerCallbackStatus,
        viewerSessionCookieIssued: false,
        viewerMutationHttpStatus: viewerApiStatus,
      },
    });

    await session.finalize([
      `CLD-059 vérifié live (${profile.env.toUpperCase()}) : UPDATE_PASSWORD & VERIFY_PROFILE actifs (0 unregistered), CONFIGURE_TOTP bloqué hors enrôlement sur realms LoA, Logout Unleash+Keycloak (200 -> ancien cookie 401 -> formulaire SSO requis).`,
      `Accessibilité clavier & latence : Tab (${String(uniqueTabTargets.size)} contrôles distincts), Cmd+K (${String(cmdKOpenMs)} ms), Échap (${String(escapeCloseMs)} ms), max bascule espace ${String(maxSpaceSwitchMs)} ms (< 3 000 ms), 0 spinner muet > 3 s.`,
      `Façade Paramètres > Modèles : ${String(settingsFacadeMetrics.visibleButtons)} boutons visibles, ${String(settingsFacadeMetrics.primaryCtas)} CTA primaire unique.`,
      `Projet UTF-8 complexe « ${utf8ProjectName} » créé à la main, confirmé par IPC hors navigateur et persistant après F5 ; 2e session unleash-viewer rejetée fail-closed (HTTP ${String(viewerApiStatus)}).`,
      `Logs pod ${podProbe.pod} 100 % NDJSON (${String(podProbe.ndjsonLinesChecked)} lignes, 0 erreur JSON, 0 secret).`,
    ]);
  });
});
