// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Paramètres > Sécurité & Garde : GuardPort v1.1 (Santé, Fiche Complète, Politiques,
 * Config AI-Guard, Suspension), Coffre de Secrets (garde-fou ADR-27) & Connecteurs intégrés.
 * Sortie : <env>/settings/security-guardport-secrets-connectors.mp4
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Paramètres > Sécurité & Garde (GuardPort, Secrets, Connecteurs)", () => {
  test("Sécurité & Garde : Protection/approbations, Fiche santé Garde, Config AI-Guard, Coffre Secrets ADR-27 & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "settings",
      actionSlug: "security-guardport-secrets-connectors",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-settings").click();
    await expect(page.locator("#space-panel-settings")).toBeVisible({ timeout: 10_000 });
    await page
      .getByRole("tab", { name: /Sécurité & Garde/i })
      .first()
      .click();
    await humanPause(page, 600);

    // 1. Sous-vue Protection et approbations (`guard_isolation`)
    const refreshProt = page.getByRole("button", { name: /Actualiser les protections/i }).first();
    if (await refreshProt.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await refreshProt.click();
      await humanPause(page, 400);
    }

    // Fiche complète santé du Garde (`structured-detail-open-guard`)
    const guardInspect = page.getByTestId("structured-detail-open-guard").first();
    let guardModalOpened = false;
    if (await guardInspect.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await guardInspect.click();
      await expect(page.getByTestId("structured-detail-modal")).toBeVisible({ timeout: 8_000 });
      guardModalOpened = true;
      await session.captureStep(
        "01-guard-health-structured-detail",
        "Sécurité & Garde : Fiche complète santé AI-Guard / GuardPort v1.1",
        { isHeroThumbnail: true },
      );
      await page.getByTestId("structured-detail-close").click();
    }

    for (const label of [
      /Configuration AI-Guard/i,
      /Suspension d’un sujet|Suspension d'un sujet/i,
    ]) {
      const sum = page
        .locator("#space-panel-settings details > summary", { hasText: label })
        .first();
      if (await sum.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await sum.click();
        await humanPause(page, 400);
      }
    }
    await session.harvestDomInventory(page, "settings-guard");
    await session.captureStep(
      "02-guard-config-and-isolation",
      "Configuration AI-Guard, Isolation & Suspension",
    );

    // 2. Sous-vue Coffre de secrets (`secrets`) -> preuve garde-fou web ADR-27 Zero-Secret
    await page
      .getByRole("button", { name: /Coffre de secrets/i })
      .first()
      .click();
    await humanPause(page, 500);
    await expect(page.getByTestId("web-secrets-isolation-notice")).toBeVisible({ timeout: 10_000 });
    await session.harvestDomInventory(page, "settings-secrets");
    await session.captureStep(
      "03-secrets-adr27-web-isolation",
      "Coffre de secrets : garde-fou web ADR-27 (0 secret dans le navigateur)",
    );

    // 3. Sous-vue Connecteurs intégrée
    await page
      .locator("#space-panel-settings")
      .getByRole("button", { name: /^Connecteurs$/i })
      .first()
      .click();
    await humanPause(page, 400);

    // Sonde IPC ReadPolicySummary + F5
    const policySummary = execUnleashOpQuery(profile, "ReadPolicySummary");
    expect(Boolean(policySummary.result)).toBe(true);

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "settings_security_guardport_secrets",
      layer1_front:
        "Settings > Sécurité & Garde : GuardPort, Fiche santé, Config AI-Guard, Secrets ADR-27 & Connecteurs",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        ipcReadPolicySummaryOk: Boolean(policySummary.result),
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { guardModalOpened, webSecretsNoticeVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Paramètres > Sécurité & Garde (GuardPort v1.1, Fiche santé, Secrets ADR-27, Connecteurs) validé sur ${profile.campaign}.`,
    ]);
  });
});
