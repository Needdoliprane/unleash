// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Idempotence Double-Clic Frénétique (CONT-012) & Navigation Back/Forward/F5.
 * Sortie : <env>/overview/double-click-idempotence-and-nav.mp4
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Double-Clic Idempotence & Historique Navigateur", () => {
  test("double-clic frénétique Créer le projet -> 0 doublon IPC + Back/Forward + F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "overview",
      actionSlug: "double-click-idempotence-and-nav",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueName = `e2e-${session.runId}-DoubleClic-${Date.now().toString(36).slice(-4)}`;

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const openCreate = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
    if (await openCreate.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await openCreate.click();
    }
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 10_000 });
    await nameInput.fill(uniqueName);
    await page
      .getByRole("button", { name: /Créer le projet/i })
      .first()
      .dblclick();

    await selectAndVerifyProjectInTopBar(page, uniqueName);
    await humanPause(page, 900);
    await session.captureStep(
      "01-double-click-idempotent",
      "Double-clic frénétique absorbé sans doublon (CONT-012)",
      { isHeroThumbnail: true },
    );

    // Navigation Back / Forward (au sein de l'application authentifiée) + F5
    await navigateSpace(page, /Workflows/i);
    await page.goto(`${profile.unleashUrl}/#workflows`, { waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await page.goto(`${profile.unleashUrl}/#settings`, { waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await page.goBack({ waitUntil: "domcontentloaded" });
    await humanPause(page, 500);
    await page.goForward({ waitUntil: "domcontentloaded" });
    await humanPause(page, 500);
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, uniqueName);
    await session.captureStep(
      "02-back-forward-f5-clean",
      "Navigation Back/Forward & F5 sans erreur",
    );

    // Sonde IPC : exactement 1 occurrence du projet créé (0 doublon)
    const listProj = execUnleashOpQuery(profile, "ListProjects");
    const rawRes = listProj.result ?? listProj;
    const projects = Array.isArray(rawRes)
      ? (rawRes as Array<{ name?: string }>)
      : Array.isArray((rawRes as Record<string, unknown> | undefined)?.projects)
        ? ((rawRes as Record<string, unknown>).projects as Array<{ name?: string }>)
        : [];
    const matches = projects.filter((p) => p.name === uniqueName);
    expect(matches.length, `Doublon détecté sur ${uniqueName}`).toBe(1);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "overview_double_click_idempotence",
      layer1_front: `Double-clic sur Créer le projet (${uniqueName}) + Back/Forward + F5`,
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        matchingProjectsInIpc: matches.length,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { zeroDuplicateConfirmed: matches.length === 1 },
      layer5_persistence_f5_and_2nd_session: { persistedAfterF5: true },
    });

    await session.finalize([
      `Idempotence double-clic (1 seule entrée en IPC, 0 doublon) & navigation Back/Forward/F5 validées sur ${profile.campaign}.`,
    ]);
  });
});
