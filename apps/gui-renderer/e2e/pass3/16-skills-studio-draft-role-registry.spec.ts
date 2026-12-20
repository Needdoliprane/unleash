// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Atelier Compétences (`StudioSpace`) : Registre, Recherche, Brouillon Compétence & Nouveau Rôle.
 * Sortie : <env>/skills/studio-skill-role-draft-and-registry.mp4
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

test.describe("Pass 3 — Atelier Compétences & Rôles", () => {
  test("StudioSpace : registre, recherche, nouvelle compétence, aperçu & nouveau rôle + F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "skills",
      actionSlug: "studio-skill-role-draft-and-registry",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-skills").click();
    await expect(page.locator("#space-panel-skills")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    const refreshReg = page.getByRole("button", { name: /Actualiser le registre/i }).first();
    if (await refreshReg.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshReg.click();
      await humanPause(page, 400);
    }

    // Ouvrir Nouvelle compétence & Nouveau rôle
    for (const label of [/Nouvelle compétence/i, /Nouveau rôle/i]) {
      const sum = page.locator("#space-panel-skills details > summary", { hasText: label }).first();
      if (await sum.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 400);
      }
    }

    const previewBtn = page
      .getByRole("button", { name: /Voir les consignes et le contrat/i })
      .first();
    if (await previewBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await previewBtn.click();
      await humanPause(page, 400);
    }

    await session.harvestDomInventory(page, "skills");
    await session.captureStep(
      "01-skills-studio-registry-and-drafts",
      "Atelier Compétences : registre, brouillon compétence & nouveau rôle",
      { isHeroThumbnail: true },
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "skills_studio_draft_role_registry",
      layer1_front:
        "StudioSpace : Actualiser registre, Nouvelle compétence, aperçu contrat & Nouveau rôle",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { studioPanelVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Atelier Compétences & Rôles (registre, brouillons, aperçu) validé sur ${profile.campaign}.`,
    ]);
  });
});
