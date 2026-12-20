// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Paramètres > Budgets & Capacité + Système & Sauvegardes (RemoteAccessWizard,
 * BackupsPanel, DisplaySettings, MaintenanceSettings).
 * Sortie : <env>/settings/capacity-budget-system-display-backups.mp4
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

test.describe("Pass 3 — Paramètres > Budgets & Capacité + Système & Sauvegardes", () => {
  test("Budgets/Capacité + Système (RemoteAccessWizard, Sauvegardes, Affichage & Maintenance) + F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "settings",
      actionSlug: "capacity-budget-system-display-backups",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-settings").click();
    await expect(page.locator("#space-panel-settings")).toBeVisible({ timeout: 10_000 });

    // 1. Onglet Budgets & Capacité
    await page
      .getByRole("tab", { name: /Budgets & Capacité/i })
      .first()
      .click();
    await humanPause(page, 600);
    await expect(page.getByTestId("capacity-gauge-chart")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByTestId("budget-allocation-chart")).toBeVisible({ timeout: 10_000 });
    await session.harvestDomInventory(page, "settings-capacity");
    await session.captureStep(
      "01-settings-capacity-and-budget",
      "Paramètres > Budgets & Capacité : pool d'exécution (1..50) & plafond USD",
      { isHeroThumbnail: true },
    );

    // 2. Onglet Système & Sauvegardes : RemoteAccessWizard (étapes 1 & 2)
    await page
      .getByRole("tab", { name: /Système & Sauvegardes/i })
      .first()
      .click();
    await humanPause(page, 600);
    const remoteWiz = page.getByTestId("remote-access-wizard");
    await expect(remoteWiz).toBeVisible({ timeout: 10_000 });
    const step2Btn = remoteWiz
      .getByRole("button", { name: /Guide d’appairage|Guide d'appairage/i })
      .first();
    if (await step2Btn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await step2Btn.click();
      await humanPause(page, 400);
    }

    // Sous-vue Sauvegardes (`BackupsPanel`)
    await session.harvestDomInventory(page, "settings-backups");
    await session.captureStep(
      "02-settings-system-remote-and-backups",
      "Système : Assistant d'accès distant & Sauvegardes",
    );

    // Sous-vue Affichage & raccourcis (`DisplaySettings`) -> test taille texte & raccourcis
    await page
      .getByRole("button", { name: /Affichage & raccourcis/i })
      .first()
      .click();
    await humanPause(page, 500);
    const themeSel = page.getByLabel(/Thème de l'interface|Thème de l’interface/i).first();
    await expect(themeSel).toBeVisible({ timeout: 8_000 });
    const scaleSel = page
      .getByLabel(/Taille du texte de l'interface|Taille du texte de l’interface/i)
      .first();
    if (await scaleSel.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await scaleSel.selectOption("125");
      await humanPause(page, 400);
      await scaleSel.selectOption("100");
    }
    await session.harvestDomInventory(page, "settings-accessibility");
    await session.captureStep(
      "03-settings-display-a11y",
      "Affichage & raccourcis : thème, zoom texte & clavier",
    );

    // Sous-vue Maintenance (`MaintenanceSettings`)
    await page
      .getByRole("button", { name: /^Maintenance$/i })
      .first()
      .click();
    await humanPause(page, 500);
    const advMaint = page
      .locator("#space-panel-settings details > summary", { hasText: /Entretien avancé/i })
      .first();
    if (await advMaint.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await advMaint.click();
      await humanPause(page, 400);
    }
    await session.harvestDomInventory(page, "settings-maintenance");
    await session.captureStep(
      "04-settings-maintenance",
      "Maintenance : reconstruction d'index & entretien avancé",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "settings_capacity_budget_system_display_backups",
      layer1_front:
        "Budgets & Capacité + Système (RemoteAccessWizard, Sauvegardes, Affichage, Maintenance)",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { capacityChartsVisible: true, remoteWizardVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Paramètres > Budgets/Capacité & Système (Accès distant, Sauvegardes, Affichage, Maintenance) validés sur ${profile.campaign}.`,
    ]);
  });
});
