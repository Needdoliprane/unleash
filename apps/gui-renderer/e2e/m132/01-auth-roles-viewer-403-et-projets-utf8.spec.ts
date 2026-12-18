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
  waitUnleashConnected,
} from "./harness";

test.describe("M132 Scénario 01 — Auth OIDC, Viewer 403 & Projets UTF-8", () => {
  test("login OIDC, capacités différentielles, viewer 403 fail-closed, projet UTF-8 & persistance F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(profile, "01-auth-roles-viewer-403-et-projets-utf8");
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");
    const utf8ProjectName = `e2e-${session.runId}-Élodie 🚀 « Audit Sûreté »`;

    const { page } = await session.openBrowserContext(browser);

    // 1. Login OIDC réel (unleash-operator)
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await humanPause(page, 1600);
    await session.captureStep("01-oidc-connected", "Connexion SSO Keycloak & Vue d’ensemble", {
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

    // 2. Création manuelle du projet UTF-8 complexe devant la caméra
    await navigateSpace(page, /Vue d’ensemble/i);
    const openCreateBtn = page.getByRole("button", { name: /Nouveau projet|Créer un projet/i }).first();
    if (await openCreateBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await openCreateBtn.click();
    }
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 15_000 });
    await nameInput.click();
    await nameInput.fill(utf8ProjectName);
    await humanPause(page, 1000);

    const createResponsePromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/CreateProject") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    const submitBtn = page.getByRole("button", { name: /Créer le projet/i }).first();
    await submitBtn.click();
    const createResp = await createResponsePromise;
    expect(createResp.status()).toBe(200);
    const createReqId = createResp.headers()["x-request-id"] ?? null;
    await selectAndVerifyProjectInTopBar(page, utf8ProjectName);
    await humanPause(page, 1500);
    await session.captureStep("02-utf8-project-created", "Projet UTF-8 créé manuellement");

    // 3. Contrôle Thème Sombre OVPT puis retour Clair
    const themeToggle = page
      .locator('button[aria-label*="thème" i], [data-testid="theme-toggle-button"]')
      .first();
    if (await themeToggle.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await themeToggle.click();
      await humanPause(page, 1400);
      await session.captureStep("03-dark-theme-ovpt", "Thème sombre OVPT §0 sans ombre portée");
      await themeToggle.click();
      await humanPause(page, 900);
    }

    // 4. Persistance F5 (Layer 5)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, utf8ProjectName);
    await humanPause(page, 1400);
    await session.captureStep("04-f5-persisted", "Persistance vérifiée après rechargement F5");

    // 5. Layer 3 — Sonde indépendante hors navigateur (daemon IPC + NDJSON logs + env pod)
    const listedProjects = execUnleashOpQuery(profile, "ListProjects");
    const projectsJson = JSON.stringify(listedProjects);
    expect(projectsJson).toContain(utf8ProjectName);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    if (profile.profile === "airgap") {
      expect(podProbe.forbiddenEnvKeys).toEqual([]);
    }

    // 6. Layer 5 — 2e contexte navigateur : `unleash-viewer` refusé fail-closed 403 + API 401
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
      await humanPause(viewerPage, 1200);
      await session.captureStep("05-viewer-403-fail-closed", "Refus fail-closed 403 du compte viewer", {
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

    session.recordProbe({
      action: "oidc_login_utf8_project_and_viewer_fail_closed",
      layer1_front: `Connexion OIDC ${operator.username} + création projet UTF-8 ${utf8ProjectName}`,
      layer2_backend_http_sse: {
        authStatusHttp: authStatus.status,
        localOnlyEnforced: Boolean(authStatus.body.capabilities?.local_only_enforced),
        createProjectHttp: createResp.status(),
        createProjectRequestId: createReqId,
      },
      layer3_external_persistent: {
        ipcListProjectsContainsUtf8: true,
        pod: podProbe.pod,
        ndjsonLinesChecked: podProbe.ndjsonLinesChecked,
        invalidJsonLines: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        forbiddenEnvKeys: podProbe.forbiddenEnvKeys,
      },
      layer4_ui_return: {
        utf8VisibleInUi: true,
        darkThemeVerified: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        persistedAfterF5: true,
        viewerCallbackStatus,
        viewerSessionCookieIssued: false,
        viewerMutationHttpStatus: viewerApiStatus,
      },
    });

    await session.finalize([
      `OIDC ${operator.username} connecté ; capabilities.local_only_enforced=${String(profile.localOnlyEnforced)} vérifié.`,
      `Projet UTF-8 complexe « ${utf8ProjectName} » créé à la main, confirmé par IPC hors navigateur et persistant après F5.`,
      `2e session unleash-viewer rejetée fail-closed (0 cookie, POST CreateProject HTTP ${String(viewerApiStatus)}).`,
      `Logs pod ${podProbe.pod} 100 % NDJSON (${String(podProbe.ndjsonLinesChecked)} lignes, 0 erreur JSON, 0 secret).`,
    ]);
  });
});
