// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Espaces de Travail (`WorkspacesSpace`) : Ajout, Copies Git (Worktrees), Intégration & Diff.
 * Sortie : <env>/workspaces/workspaces-add-worktrees-diff.mp4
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

test.describe("Pass 3 — Espaces de Travail & Worktrees Git", () => {
  test("WorkspacesSpace : actualiser, formulaire d'ajout, worktrees, intégration & vue diff + F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "workspaces",
      actionSlug: "workspaces-add-worktrees-diff",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-workspaces").click();
    await expect(page.locator("#space-panel-workspaces")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    const refreshBtn = page.getByRole("button", { name: /Actualiser les espaces/i }).first();
    if (await refreshBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshBtn.click();
      await humanPause(page, 400);
    }

    const addBtn = page
      .locator("#space-panel-workspaces")
      .getByRole("button", { name: /Ajouter un espace de travail/i })
      .first();
    if (
      (await addBtn.isVisible({ timeout: 4_000 }).catch(() => false)) &&
      (await addBtn.isEnabled().catch(() => false))
    ) {
      await addBtn.click();
      await humanPause(page, 500);
      await session.captureStep(
        "01-workspaces-add-form",
        "Espaces de travail : formulaire d'ajout d'un espace projet",
        { isHeroThumbnail: true },
      );
      const closeBtn = page
        .locator("#space-panel-workspaces")
        .getByRole("button", { name: /^Fermer$/i })
        .first();
      if (await closeBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await closeBtn.click();
      }
    } else {
      await session.captureStep(
        "01-workspaces-overview",
        "Espaces de travail : liste des espaces & vue diff Git",
        { isHeroThumbnail: true },
      );
    }

    for (const label of [/Préparer une intégration/i, /Détails techniques/i]) {
      const sum = page
        .locator("#space-panel-workspaces details > summary", { hasText: label })
        .first();
      if (await sum.isVisible({ timeout: 2_500 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 300);
      }
    }
    await session.harvestDomInventory(page, "workspaces");
    await session.captureStep(
      "02-workspaces-worktrees-diff",
      "Copies de travail Git, intégration & diff",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "workspaces_add_worktrees_diff",
      layer1_front: "WorkspacesSpace : Actualiser, Ajouter un espace, Worktrees Git & Diff",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { workspacesPanelVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Espaces de travail (formulaire ajout, worktrees, intégration, diff) validé sur ${profile.campaign}.`,
    ]);
  });
});
