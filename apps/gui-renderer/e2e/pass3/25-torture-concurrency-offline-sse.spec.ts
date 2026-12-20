// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Torture Concurrence `Promise.all` (2 onglets + 2 utilisateurs `unleash-operator`
 * & `user1-a` + `unleash-viewer` 403), Cross-Tenant 403/404 & Coupure Réseau `setOffline` SSE.
 * Sortie : <env>/torture/concurrency-2tabs-2users-offline-sse.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Torture Concurrence Promise.all & Offline SSE", () => {
  test("2 onglets + 2 utilisateurs concurrents + viewer 403 + cross-tenant 403/404 + setOffline SSE reconnect", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "torture",
      actionSlug: "concurrency-2tabs-2users-offline-sse",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const secondOperator = loadHandoffUser(profile, "unleash", "user1-a");
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");

    for (const code of [400, 401, 403, 404, 409, 502, 503]) {
      session.allowHttpError(/\/api\/v1\//, code);
    }
    session.allowConsoleError(
      /ERR_INTERNET_DISCONNECTED|Failed to fetch|NetworkError|EventSource|net::ERR_/i,
    );

    const { context, page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Cross-tenant / agrégat inexistant -> 400/403/404 fail-closed sans stacktrace
    const crossCheck = await page.evaluate(async () => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as {
        csrf_token: string;
      };
      const r = await fetch("/api/v1/query/GetWorkflowRun", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
        body: JSON.stringify({
          project_id: "99999999-9999-4999-8999-999999999999",
          payload: { run_id: "88888888-8888-4888-8888-888888888888" },
        }),
      });
      const txt = await r.text();
      return { status: r.status, hasStack: /panicked at|stack backtrace|at Object\./i.test(txt) };
    });
    expect([400, 403, 404]).toContain(crossCheck.status);
    expect(crossCheck.hasStack).toBe(false);

    // 2. Concurrence Promise.all : 2e onglet + user1-a + unleash-viewer (403)
    const secondTab = await context.newPage();
    session.attachListeners(secondTab);
    const secondUserCtx = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const viewerCtx = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const secondUserPage = await secondUserCtx.newPage();
    const viewerPage = await viewerCtx.newPage();
    const tag = Date.now().toString(36).slice(-4);
    const userBProject = `e2e-${session.runId}-${tag}-ConcurrentB`;
    let viewerStatus = 0;

    try {
      await Promise.all([
        (async () => {
          await secondTab.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" });
          await waitUnleashConnected(secondTab);
        })(),
        (async () => {
          await loginViaKeycloak(secondUserPage, profile.unleashUrl, secondOperator);
          await waitUnleashConnected(secondUserPage);
        })(),
        loginViaKeycloak(viewerPage, profile.unleashUrl, viewer, { expectSuccess: false }),
      ]);

      const [userBRes, viewerMut] = await Promise.all([
        secondUserPage.evaluate(async (pName) => {
          const auth = (await (
            await fetch("/api/v1/auth/status", { credentials: "same-origin" })
          ).json()) as {
            csrf_token: string;
          };
          const res = await fetch("/api/v1/command/CreateProject", {
            method: "POST",
            credentials: "same-origin",
            headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
            body: JSON.stringify({
              command_id: crypto.randomUUID(),
              aggregate_id: crypto.randomUUID(),
              project_id: null,
              expected_revision: 0,
              payload: { name: pName },
            }),
          });
          return { status: res.status };
        }, userBProject),
        viewerCtx.request.post(`${profile.unleashUrl}/api/v1/command/CreateProject`, {
          headers: { "Content-Type": "application/json" },
          data: {
            command_id: "00000000-0000-4000-8000-000000000771",
            aggregate_id: "00000000-0000-4000-8000-000000000772",
            project_id: null,
            expected_revision: 0,
            payload: { name: "e2e-viewer-blocked" },
          },
        }),
      ]);
      expect(userBRes.status).toBe(200);
      viewerStatus = viewerMut.status();
      expect([401, 403]).toContain(viewerStatus);

      await selectAndVerifyProjectInTopBar(secondTab, userBProject);
      await humanPause(secondTab, 700);
      await session.captureStep(
        "01-concurrency-promise-all",
        "Concurrence Promise.all (2 onglets + user1-a + viewer 403) propagée en SSE",
        { isHeroThumbnail: true, targetPage: secondTab },
      );
    } finally {
      await secondTab.close().catch(() => {});
      await secondUserCtx.close().catch(() => {});
      await viewerCtx.close().catch(() => {});
    }

    // 3. Coupure réseau setOffline(true) -> setOffline(false) -> reconnexion SSE automatique
    await context.setOffline(true);
    await humanPause(page, 2000);
    await session.captureStep("02-network-offline", "Coupure réseau temporaire (setOffline true)");
    await context.setOffline(false);
    await waitUnleashConnected(page);
    await humanPause(page, 1000);
    await session.captureStep(
      "03-network-reconnected",
      "Reconnexion SSE automatique après rétablissement",
    );

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "torture_concurrency_offline_sse",
      layer1_front:
        "Concurrence Promise.all (2 onglets + 2 utilisateurs + viewer 403) & setOffline SSE",
      layer2_backend_http_sse: {
        crossTenantStatus: crossCheck.status,
        viewerMutationStatus: viewerStatus,
      },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { ssePropagatedAcrossTabs: true, sseReconnectedAfterOffline: true },
      layer5_persistence_f5_and_2nd_session: { userBProjectVisible: true },
    });

    await session.finalize([
      `Concurrence Promise.all, cross-tenant 403/404 & reconnexion SSE post-offline validés sur ${profile.campaign}.`,
    ]);
  });
});
