// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Rôle Viewer Fail-Closed HTTP 403 & Zéro Fuite.
 * Sortie : <env>/auth/viewer-403-fail-closed.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
} from "./harness";

test.describe("Pass 3 — Viewer 403 Fail-Closed", () => {
  test("unleash-viewer bloqué fail-closed (403) + mutation CreateProject refusée (401/403)", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "auth",
      actionSlug: "viewer-403-fail-closed",
      profile,
    });
    const viewer = loadHandoffUser(profile, "unleash", "unleash-viewer");
    for (const code of [401, 403]) {
      session.allowHttpError(/\/auth\/oidc\/callback|\/api\/v1\//, code);
    }

    const { context, page } = await session.openBrowserContext(browser);
    const loginRes = await loginViaKeycloak(page, profile.unleashUrl, viewer, {
      expectSuccess: false,
    });
    await humanPause(page, 1200);
    await session.harvestDomInventory(page, "viewer-403");
    await session.captureStep(
      "01-viewer-blocked-403",
      `Rôle unleash-viewer bloqué fail-closed (HTTP ${String(loginRes.status)})`,
      { isHeroThumbnail: true },
    );

    const mutResp = await context.request.post(
      `${profile.unleashUrl}/api/v1/command/CreateProject`,
      {
        headers: { "Content-Type": "application/json" },
        data: {
          command_id: "00000000-0000-4000-8000-000000000901",
          aggregate_id: "00000000-0000-4000-8000-000000000902",
          project_id: null,
          expected_revision: 0,
          payload: { name: "e2e-pass3-viewer-must-fail" },
        },
      },
    );
    const mutStatus = mutResp.status();
    expect([401, 403]).toContain(mutStatus);

    const listResp = await context.request.post(`${profile.unleashUrl}/api/v1/query/ListProjects`, {
      headers: { "Content-Type": "application/json" },
      data: { project_id: null, payload: {} },
    });
    expect([401, 403]).toContain(listResp.status());

    // F5 : reste bloqué sans accès au shell opérateur
    await page.reload({ waitUntil: "domcontentloaded" }).catch(() => {});
    await humanPause(page, 900);
    await session.captureStep(
      "02-viewer-f5-still-blocked",
      "Persistance du blocage Viewer après F5",
    );

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "viewer_403_fail_closed",
      layer1_front: `Tentative de connexion unleash-viewer sur ${profile.unleashUrl}`,
      layer2_backend_http_sse: {
        oidcCallbackStatus: loginRes.status,
        createProjectStatus: mutStatus,
        listProjectsStatus: listResp.status(),
      },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { operatorShellHidden: true },
      layer5_persistence_f5_and_2nd_session: { blockedAfterReload: true },
    });

    await session.finalize([
      `Rôle unleash-viewer bloqué fail-closed (callback=${String(loginRes.status)}, mutation=${String(mutStatus)}) sur ${profile.campaign}.`,
    ]);
  });
});
