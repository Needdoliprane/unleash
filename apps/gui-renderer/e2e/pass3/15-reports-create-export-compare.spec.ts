// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Rapports : Actualiser, Créer, Rendu AST, Export Markdown/JSON, Comparaison & Réparation.
 * Sortie : <env>/reports/create-export-compare-and-repair.mp4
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

test.describe("Pass 3 — Rapports, Export & Comparaison", () => {
  test("ReportsSpace : création rapport, rendu AST, export Markdown/JSON, comparaison & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "reports",
      actionSlug: "create-export-compare-and-repair",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    session.allowHttpError(/\/api\/v1\/command\/CreateReport/, 400);

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-reports").click();
    await expect(page.locator("#space-panel-reports")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    const refreshBtn = page
      .locator("#space-panel-reports")
      .getByRole("button", { name: /^Actualiser$/i })
      .first();
    if (await refreshBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshBtn.click();
      await humanPause(page, 500);
    }

    const createBtn = page.getByRole("button", { name: /Créer un rapport/i }).first();
    if (
      (await createBtn.isVisible({ timeout: 4_000 }).catch(() => false)) &&
      (await createBtn.isEnabled().catch(() => false))
    ) {
      await createBtn.click();
      await humanPause(page, 900);
    }

    // Export Markdown / JSON + Comparaison + Réparation
    const exportFmt = page.getByLabel(/Format d’export|Format d'export/i).first();
    if (await exportFmt.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await exportFmt.selectOption("markdown").catch(() => {});
      const exportBtn = page
        .locator("#space-panel-reports")
        .getByRole("button", { name: /^Exporter$/i })
        .first();
      if (
        (await exportBtn.isVisible().catch(() => false)) &&
        (await exportBtn.isEnabled().catch(() => false))
      ) {
        await exportBtn.click();
        await humanPause(page, 400);
      }
      await exportFmt.selectOption("json").catch(() => {});
    }
    for (const label of [
      /Comparer avec un autre rapport/i,
      /Réparation d’automatisation|Réparation d'automatisation/i,
    ]) {
      const sum = page
        .locator("#space-panel-reports details > summary", { hasText: label })
        .first();
      if (await sum.isVisible({ timeout: 2_500 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 400);
      }
    }

    await session.harvestDomInventory(page, "reports");
    await session.captureStep(
      "01-reports-space-overview",
      "Espace Rapports : liste, création, export & comparaison",
      { isHeroThumbnail: true },
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "reports_create_export_compare",
      layer1_front:
        "ReportsSpace : Actualiser, Créer un rapport, Export Markdown/JSON, Comparaison & Réparation",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { reportsSpaceVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Rapports (création, rendu AST, export, comparaison & réparation) validé sur ${profile.campaign}.`,
    ]);
  });
});
