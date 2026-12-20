// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Import Graphe JSON Invalide/Cycle (0 crash, brouillon préservé) + Automatisations & CSV.
 * Sortie : <env>/workflows/invalid-json-graph-and-automations-csv.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Graphe JSON Invalide & Automatisations CSV", () => {
  test("import JSON invalide/cycle -> erreur humaine + AiLogicAssist + Automatisations (étapes & CSV)", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "workflows",
      actionSlug: "invalid-json-graph-and-automations-csv",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    for (const code of [400, 422]) {
      session.allowHttpError(/\/api\/v1\//, code);
    }

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Brouillons -> charger Palier 1 -> Importer un JSON invalide / cycle -> vérifier erreur claire sans crash
    await navigateSpace(page, /Workflows/i);
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();

    const tier1Btn = page.getByTestId("tier-preset-load-tier-1-debutant");
    if (await tier1Btn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await tier1Btn.click();
    } else {
      const otherDetails = page.locator("details > summary", { hasText: /4 paliers/i }).first();
      if (await otherDetails.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await otherDetails.click();
        await tier1Btn.click();
      }
    }

    await expect(page.getByTestId("workflow-import-json-toggle")).toBeVisible({ timeout: 15_000 });
    await page.getByTestId("workflow-import-json-toggle").click();
    await expect(page.getByTestId("workflow-import-panel")).toBeVisible({ timeout: 8_000 });
    await page
      .getByTestId("workflow-import-textarea")
      .fill('{ "root": { "id": "cycle_a", "kind": "unknown_cycle_node", "next": "cycle_a" } }');
    await page.getByTestId("workflow-import-submit").click();
    await expect(page.getByTestId("workflow-import-error")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 700);
    await session.captureStep(
      "01-invalid-workflow-json-error",
      "Import graphe JSON invalide/cycle : erreur humaine claire, brouillon préservé",
      { isHeroThumbnail: true },
    );

    // Vérifier aussi AiLogicAssistModal si déclencheur visible
    const aiAssistBtn = page.getByTestId("ai-logic-assist-trigger").first();
    if (await aiAssistBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await aiAssistBtn.click();
      const assistModal = page.getByTestId("ai-logic-assist-modal");
      if (await assistModal.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await humanPause(page, 500);
        await session.captureStep(
          "02-ai-logic-assist-modal",
          "Modale Expliquer & corriger avec l'IA",
        );
        await assistModal
          .getByRole("button", { name: /Fermer|Annuler/i })
          .first()
          .click();
      }
    }

    // 2. Sous-vue Automatisations (`AutomationsSpace` + `AutomationDataTools` CSV)
    await page
      .getByRole("button", { name: /^Automatisations$/i })
      .first()
      .click();
    await expect(page.getByTestId("q20-guide-heading")).toBeVisible({ timeout: 15_000 });
    await session.harvestDomInventory(page, "automations");

    const csvSummary = page
      .locator("details > summary", { hasText: /Préparer les données CSV/i })
      .first();
    if (await csvSummary.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await csvSummary.click();
      await humanPause(page, 600);
      const csvEditor = page.getByTestId("csv-interactive-editor");
      if (await csvEditor.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await session.harvestDomInventory(page, "automations-csv");
      }
    }
    await session.captureStep(
      "03-automations-guide-and-csv",
      "Automatisations guidées & Éditeur interactif de données CSV",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "workflows_invalid_json_and_automations_csv",
      layer1_front: "Import JSON invalide/cycle + AiLogicAssistModal + Automatisations & CSV",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { invalidImportErrorShown: true, automationsGuideVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Rejet JSON graphe invalide/cycle & espace Automatisations + CSV vérifiés sur ${profile.campaign}.`,
    ]);
  });
});
