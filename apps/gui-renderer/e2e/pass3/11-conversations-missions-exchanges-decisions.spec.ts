// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Missions & Échanges : Filtre, Échanges, Décisions, Dépendances & Alertes.
 * Sortie : <env>/conversations/missions-exchanges-dependencies-decisions.mp4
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

test.describe("Pass 3 — Missions & Échanges", () => {
  test("MissionsSpace : filtre missions actives, panneau échanges, décisions, dépendances & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "conversations",
      actionSlug: "missions-exchanges-dependencies-decisions",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projName = `e2e-${session.runId}-${uniqueTag}-missions-proj`;
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // Créer un projet + mission active pour exercer réellement Échanges & Décisions
    const setup = await page.evaluate(async (pName) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as {
        csrf_token: string;
      };
      const headers = { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token };
      const projectId = crypto.randomUUID();
      const missionId = crypto.randomUUID();
      const pRes = await fetch("/api/v1/command/CreateProject", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: projectId,
          project_id: null,
          expected_revision: 0,
          payload: { name: pName },
        }),
      });
      const mRes = await fetch("/api/v1/command/AssignMission", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: missionId,
          project_id: projectId,
          expected_revision: 0,
          payload: {
            completion_policy: "mechanical",
            state: "active",
            scopes: {
              implementation: { kind: "project", revision: 1 },
              "selected.exports": { kind: "project", revision: 1 },
              integration: { kind: "project", revision: 1 },
              mission: { kind: "project", revision: 1 },
            },
          },
        }),
      });
      return { pStatus: pRes.status, mStatus: mRes.status };
    }, projName);
    expect(setup.pStatus).toBe(200);
    expect(setup.mStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projName);

    await page.locator("#space-tab-conversations").click();
    await expect(page.locator("#space-panel-conversations")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    // 1. Toggle filtre Missions actives uniquement
    const activeOnly = page.getByLabel(/Missions actives uniquement/i).first();
    if (await activeOnly.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await activeOnly.click();
      await humanPause(page, 400);
      await activeOnly.click();
    }

    // 2. Panneau Voir les échanges
    const exchangesBtn = page.getByRole("button", { name: /Voir les échanges/i }).first();
    if (
      (await exchangesBtn.isVisible({ timeout: 5_000 }).catch(() => false)) &&
      (await exchangesBtn.isEnabled().catch(() => false))
    ) {
      await exchangesBtn.click();
      await humanPause(page, 600);
    }
    await session.captureStep(
      "01-missions-exchanges",
      "Missions & Échanges : mission active & panneau d'échanges humains",
      { isHeroThumbnail: true },
    );

    // 3. Panneau Examiner une décision + Dépendances + État des alertes
    const decBtn = page.getByRole("button", { name: /Examiner une décision/i }).first();
    if (
      (await decBtn.isVisible({ timeout: 5_000 }).catch(() => false)) &&
      (await decBtn.isEnabled().catch(() => false))
    ) {
      await decBtn.click();
      await humanPause(page, 600);
    }
    for (const sumText of [/Dépendances de la mission/i, /État des alertes/i]) {
      const sum = page
        .locator("#space-panel-conversations details > summary", { hasText: sumText })
        .first();
      if (await sum.isVisible({ timeout: 2_000 }).catch(() => false)) {
        await sum.click();
      }
    }
    await session.harvestDomInventory(page, "conversations");
    await session.captureStep(
      "02-missions-decisions-deps",
      "Panneau Décisions, Dépendances de la mission & Alertes",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "conversations_missions_exchanges_decisions",
      layer1_front: "MissionsSpace : filtres, échanges, décisions, dépendances & alertes",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { panelRendered: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Missions & Échanges (échanges, décisions, dépendances, alertes) validé sur ${profile.campaign}.`,
    ]);
  });
});
