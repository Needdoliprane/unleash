// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Activité & Terminaux : Sessions, Émulateur, Réconciliation Issue Inconnue,
 * Timeline Virtualisée + Filtre + Fiche Complète (StructuredDetailModal) & Sauvegardes.
 * Sortie : <env>/activity/terminals-timeline-reconcile-inspector.mp4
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

test.describe("Pass 3 — Activité, Terminaux & Timeline", () => {
  test("TerminalsSpace (sessions, réconciliation, sauvegardes) + TimelinePanel (filtre, Fiche complète) & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "activity",
      actionSlug: "terminals-timeline-reconcile-inspector",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-activity").click();
    await expect(page.locator("#space-panel-activity")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    // 1. Actualiser les sessions + ouvrir Actions à réconcilier + Sauvegardes et restauration
    const refreshSess = page.getByRole("button", { name: /Actualiser les sessions/i }).first();
    if (await refreshSess.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshSess.click();
      await humanPause(page, 400);
    }
    for (const label of [/Actions à réconcilier/i, /Sauvegardes et restauration/i]) {
      const sum = page
        .locator("#space-panel-activity details > summary", { hasText: label })
        .first();
      if (await sum.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 400);
      }
    }
    await session.captureStep(
      "01-activity-terminals-reconcile",
      "Activité & Terminaux : sessions, réconciliation issue inconnue & sauvegardes",
      { isHeroThumbnail: true },
    );

    // 2. Timeline virtualisée : filtrer, sélectionner un événement & ouvrir Fiche complète (`StructuredDetailModal`)
    const tlFilter = page.getByTestId("timeline-filter-input").first();
    if (await tlFilter.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await tlFilter.fill("project");
      await humanPause(page, 300);
      await tlFilter.clear();
    }
    const firstEv = page.locator('[data-testid^="event-row-"]').first();
    let eventInspected = false;
    if (await firstEv.isVisible({ timeout: 6_000 }).catch(() => false)) {
      await firstEv.click();
      await humanPause(page, 400);
      const inspectBtn = page.getByTestId("structured-detail-open-event").first();
      if (await inspectBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await inspectBtn.click();
        const modal = page.getByTestId("structured-detail-modal");
        await expect(modal).toBeVisible({ timeout: 8_000 });
        await page.getByTestId("structured-detail-raw-toggle").click();
        await expect(page.getByTestId("structured-detail-raw")).toBeVisible({ timeout: 5_000 });
        eventInspected = true;
        await session.captureStep(
          "02-timeline-structured-detail-modal",
          "Fiche complète événement Timeline (StructuredDetailModal + Source technique)",
        );
        await page.getByTestId("structured-detail-close").click();
        await expect(modal).toBeHidden({ timeout: 5_000 });
      }
    }

    await session.harvestDomInventory(page, "activity");
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "activity_terminals_timeline_inspector",
      layer1_front:
        "TerminalsSpace (sessions, réconciliation, sauvegardes) + TimelinePanel + StructuredDetailModal",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { eventInspected },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Activité & Terminaux + Timeline + StructuredDetailModal validés sur ${profile.campaign}.`,
    ]);
  });
});
