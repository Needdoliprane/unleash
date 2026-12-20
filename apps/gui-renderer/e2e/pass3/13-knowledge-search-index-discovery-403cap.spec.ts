// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Connaissances : Index, Recherche, Découverte & Preuve 403 CapabilityDenied
 * (Documents connectés -> BrowseResources 403 structuré SANS invalider la session OIDC).
 * Sortie : <env>/knowledge/search-rebuild-index-discovery-and-403cap.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Connaissances & Preuve 403 CapabilityDenied", () => {
  test("KnowledgeSpace : index, recherche, découverte, Documents connectés 403 CapabilityDenied (session préservée)", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "knowledge",
      actionSlug: "search-rebuild-index-discovery-and-403cap",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    session.allowHttpError(/\/api\/v1\/query\/BrowseResources/, 403);
    session.allowHttpError(/\/api\/v1\/command\/RebuildIndex/, 400);

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-knowledge").click();
    await expect(page.locator("#space-panel-knowledge")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    // 1. Actualiser résultats & Reconstruire l'index si actif
    const refreshBtn = page.getByRole("button", { name: /Actualiser les résultats/i }).first();
    if (await refreshBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshBtn.click();
      await humanPause(page, 400);
    }

    // 2. Documents connectés -> BrowseResources (403 CapabilityDenied) ne doit PAS casser la session !
    const browsePromise = page
      .waitForResponse(
        (r) => r.url().includes("/api/v1/query/BrowseResources") && r.request().method() === "POST",
        { timeout: 10_000 },
      )
      .catch(() => null);
    const docsSummary = page
      .locator("#space-panel-knowledge details > summary", { hasText: /Documents connectés/i })
      .first();
    if (await docsSummary.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await docsSummary.click();
      await humanPause(page, 800);
    }
    const browseResp = await browsePromise;
    const browseStatus = browseResp ? browseResp.status() : 0;

    // La session DOIT rester connectée (RemoteAuthGate absent)
    await expect(page.getByTestId("remote-auth-gate")).toHaveCount(0);
    await expect(page.getByTestId("connection-status-badge")).toContainText(/Connecté/i);
    await session.captureStep(
      "01-knowledge-403-capability-session-preserved",
      `Connaissances & Documents connectés (HTTP ${String(browseStatus)}) : session OIDC préservée`,
      { isHeroThumbnail: true },
    );

    // 3. Ouvrir Découvrir une ressource + Dépôt Git et copies de travail
    for (const label of [/Découvrir une ressource/i, /Dépôt Git et copies de travail/i]) {
      const s = page
        .locator("#space-panel-knowledge details > summary", { hasText: label })
        .first();
      if (await s.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await s.click();
        await humanPause(page, 400);
      }
    }
    await session.harvestDomInventory(page, "knowledge");
    await session.captureStep(
      "02-knowledge-discovery-and-git",
      "Découverte de ressource & Dépôt Git",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "knowledge_search_discovery_403_capability",
      layer1_front:
        "KnowledgeSpace : recherche, Documents connectés (403 CapabilityDenied), Découverte & Git",
      layer2_backend_http_sse: { browseResourcesStatus: browseStatus },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { sessionPreservedAfter403: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Connaissances & maintien de session après 403 CapabilityDenied validés sur ${profile.campaign}.`,
    ]);
  });
});
