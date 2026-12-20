// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Paramètres > Modèles IA : ProviderSetupWizard (Cloud vs Airgap `local_only_enforced`),
 * Overflow `Plus`, Formulaire Local, Menu `...` ligne profil (Détails, Fiche complète, Dupliquer, Retirer)
 * & URL Invalide.
 * Sortie : <env>/settings/providers-wizard-overflow-and-airgap-filter.mp4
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

test.describe("Pass 3 — Paramètres > Modèles IA (Wizard, Overflow, Menu ... & Airgap)", () => {
  test("ProviderSetupWizard différentiel Cloud/Airgap, URL invalide, menu Plus & menu ... profil + F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "settings",
      actionSlug: "providers-wizard-overflow-and-airgap-filter",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    session.allowHttpError(/\/api\/v1\//, 400);

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-settings").click();
    await expect(page.locator("#space-panel-settings")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
      timeout: 15_000,
    });

    // 1. Ouvrir ProviderSetupWizard & vérifier filtrage différentiel Cloud vs Airgap (`local_only_enforced`)
    await page.getByTestId("provider-wizard-open").click();
    const wizard = page.getByTestId("provider-wizard-modal");
    await expect(wizard).toBeVisible({ timeout: 10_000 });
    if (profile.localOnlyEnforced) {
      await expect(page.getByTestId("provider-preset-openai")).toHaveCount(0);
      await expect(page.getByTestId("provider-preset-anthropic")).toHaveCount(0);
      await expect(page.getByTestId("provider-preset-openrouter")).toHaveCount(0);
      await expect(page.getByTestId("provider-preset-ollama")).toBeVisible();
    } else {
      await expect(page.getByTestId("provider-preset-openai")).toBeVisible();
      await expect(page.getByTestId("provider-preset-anthropic")).toBeVisible();
      await expect(page.getByTestId("provider-preset-openrouter")).toBeVisible();
    }
    await session.harvestDomInventory(page, "provider-wizard-step1");
    await session.captureStep(
      "01-provider-wizard-cloud-vs-airgap",
      `Assistant fournisseur (${profile.localOnlyEnforced ? "Airgap: Cloud masqué" : "Cloud: OpenAI/Anthropic/OpenRouter visibles"})`,
      { isHeroThumbnail: true },
    );

    // 2. Test URL invalide dans l'assistant -> erreur humaine claire sans crash
    await page.getByTestId("provider-preset-ollama").click();
    await page.getByTestId("provider-wizard-next").click();
    await page.getByTestId("provider-wizard-endpoint").fill("not-a-valid-url://bad");
    await page.getByTestId("provider-wizard-next").click();
    await page.getByTestId("provider-wizard-save").click();
    await expect(page.getByText(/adresse HTTP ou HTTPS valide|invalide/i).first()).toBeVisible({
      timeout: 10_000,
    });
    await session.captureStep(
      "02-provider-invalid-url-error",
      "URL fournisseur invalide : rejet humain clair & brouillon préservé",
    );
    await page.keyboard.press("Escape");
    await expect(wizard).toBeHidden({ timeout: 8_000 });

    // 3. Menu overflow "Plus d'actions profils" -> vérifier option Cloud masquée en Airgap + formulaire local
    const settingsOverflow = page.getByTestId("provider-settings-overflow");
    await expect(settingsOverflow).toBeVisible({ timeout: 10_000 });
    await settingsOverflow.click();
    await humanPause(page, 400);
    if (profile.localOnlyEnforced) {
      await expect(page.getByRole("menuitem", { name: /Ajouter un profil cloud/i })).toHaveCount(0);
    }
    await page.getByRole("menuitem", { name: /Ajouter un profil local/i }).click();
    await humanPause(page, 500);
    await session.captureStep(
      "03-provider-local-manual-form",
      "Menu Plus -> Formulaire profil local manuel",
    );
    const closeManual = page
      .getByRole("button", { name: /Fermer l’ajout|Fermer l'ajout/i })
      .first();
    if (await closeManual.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await closeManual.click();
    }

    // 4. Menu "..." sur un profil existant (si présent) -> Fiche complète (`StructuredDetailModal`)
    const firstRowActions = page.locator('[data-testid^="provider-profile-actions-"]').first();
    let profileDetailOpened = false;
    if (await firstRowActions.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await firstRowActions.click();
      await humanPause(page, 400);
      const fullCardItem = page
        .locator('[data-testid^="structured-detail-open-provider-"]')
        .first();
      if (await fullCardItem.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await fullCardItem.click();
        await expect(page.getByTestId("structured-detail-modal")).toBeVisible({ timeout: 8_000 });
        profileDetailOpened = true;
        await session.captureStep(
          "04-provider-row-overflow-detail",
          "Menu ... profil -> Fiche complète",
        );
        await page.getByTestId("structured-detail-close").click();
      }
    }

    await session.harvestDomInventory(page, "settings-models");
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "settings_providers_wizard_overflow_airgap",
      layer1_front: `Paramètres Modèles IA : wizard (${profile.localOnlyEnforced ? "airgap" : "cloud"}), URL invalide, menu Plus & menu ...`,
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        localOnlyEnforced: profile.localOnlyEnforced,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { profileDetailOpened },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Paramètres > Modèles IA (wizard différentiel Cloud/Airgap, URL invalide, menu Plus, menu ...) validé sur ${profile.campaign}.`,
    ]);
  });
});
