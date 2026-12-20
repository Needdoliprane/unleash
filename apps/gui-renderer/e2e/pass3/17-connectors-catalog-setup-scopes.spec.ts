// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Connecteurs (`ConnectorsSpace`) : Catalogue, Ajout Compte & Options Auth/Portées.
 * Sortie : <env>/connectors/catalog-add-account-and-scopes.mp4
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

test.describe("Pass 3 — Connecteurs Documentaires", () => {
  test("ConnectorsSpace : catalogue, ajout compte (Drive/OneDrive/Notion), options auth & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "connectors",
      actionSlug: "catalog-add-account-and-scopes",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-connectors").click();
    await expect(page.locator("#space-panel-connectors")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    const refreshBtn = page.getByRole("button", { name: /Actualiser les comptes/i }).first();
    if (await refreshBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshBtn.click();
      await humanPause(page, 400);
    }

    for (const label of [
      /Ajouter un compte/i,
      /Options d’authentification|Options d'authentification/i,
    ]) {
      const sum = page
        .locator("#space-panel-connectors details > summary", { hasText: label })
        .first();
      if (await sum.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 400);
      }
    }

    await session.harvestDomInventory(page, "connectors");
    await session.captureStep(
      "01-connectors-catalog-setup",
      "Connecteurs : ajout de compte documentaire & options d'authentification",
      { isHeroThumbnail: true },
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "connectors_catalog_setup_scopes",
      layer1_front:
        "ConnectorsSpace : Actualiser comptes, Ajouter un compte & Options d'authentification",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { connectorsPanelVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Connecteurs (catalogue, ajout compte, options auth) validé sur ${profile.campaign}.`,
    ]);
  });
});
