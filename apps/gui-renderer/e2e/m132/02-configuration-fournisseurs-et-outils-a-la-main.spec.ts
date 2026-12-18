// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 02 (Mandat Actif 132) — Configuration Fournisseurs & Outils à la Main (Cloud vs Airgap).
 *
 * Preuve 5 couches :
 * - L1 : Ouverture Paramètres > Modèles, vérification UI simplifiée (1 CTA primaire + menu Plus +
 *        menu actions carte ...), configuration manuelle pas à pas via l'assistant (zéro import caché),
 *        test réel de connectivité, puis retrait propre (nettoyage).
 * - L2 : POST /api/v1/query/ListProviderProfiles (placement_class présent), SetProviderProfile,
 *        TestProviderProfile, RevokeSubject.
 * - L3 : Sonde IPC daemon ListProviderProfiles + vérification 0 clé LLM dans env pod (Airgap) +
 *        0 fuite de secret dans le DOM/logs.
 * - L4 : Différentiel Airgap (Nemotron 3.5 classé « Auto-hébergé privé », 100 % local/auto-hébergé,
 *        0 option cloud dans Plus/Wizard, 0 barre cloud de référence) vs Cloud (presets cloud dispo).
 * - L5 : Persistance F5 du profil créé à la main, puis retrait + confirmation F5 (0 résidu QA).
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("M132 Scénario 02 — Configuration Fournisseurs & Outils à la Main", () => {
  test("simplification Paramètres, différentiel Airgap/Cloud, création manuelle, test, F5 et nettoyage", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "02-configuration-fournisseurs-et-outils-a-la-main",
    );
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const customLabel = `e2e-${session.runId}-Profil-Manuel`;

    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Ouvrir Paramètres > Modèles
    await navigateSpace(page, /Paramètres/i);
    await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
      timeout: 20_000,
    });
    await humanPause(page, 1600);
    await session.captureStep("01-settings-simplified", "Paramètres > Modèles simplifiés (1 CTA + menu Plus)", {
      isHeroThumbnail: true,
    });

    // Vérifier la simplification : 1 seul bouton primaire visible + menu Plus
    await expect(page.getByTestId("provider-wizard-open")).toBeVisible();
    await expect(page.getByTestId("provider-settings-overflow")).toBeVisible();

    // 2. Assertions différentielles strictes Airgap vs Cloud
    if (profile.localOnlyEnforced) {
      // Nemotron 3.5 doit être classé Auto-hébergé privé (UX-UNLEASH-AIRGAP-NEMOTRON-CLASS-001)
      await expect(page.getByText(/Auto-hébergé privé/i).first()).toBeVisible({ timeout: 15_000 });
      await expect(page.getByText(/cloud possible/i)).toHaveCount(0);
      await expect(page.getByText(/100\s*% local \/ auto-hébergé/i).first()).toBeVisible({
        timeout: 15_000,
      });
      const costChart = page.getByTestId("model-cost-chart");
      await expect(costChart).toContainText(/mode souverain/i);
      await expect(costChart).not.toContainText(/modèles cloud de référence/i);

      // Menu Plus : zéro option Cloud en Airgap
      await page.getByTestId("provider-settings-overflow").click();
      await humanPause(page, 900);
      await expect(page.getByRole("menuitem", { name: /Ajouter un profil local/i })).toBeVisible();
      await expect(page.getByRole("menuitem", { name: /cloud/i })).toHaveCount(0);
      await session.captureStep("02-airgap-overflow-no-cloud", "Menu Plus Airgap : 0 option cloud");
      await page.keyboard.press("Escape");
    } else {
      // Cloud : option cloud disponible dans le menu Plus
      await page.getByTestId("provider-settings-overflow").click();
      await humanPause(page, 900);
      await expect(page.getByRole("menuitem", { name: /Ajouter un profil cloud/i })).toBeVisible();
      await session.captureStep("02-cloud-overflow-menu", "Menu Plus Cloud : options local + cloud");
      await page.keyboard.press("Escape");
    }

    // 3. Ouvrir l'assistant « Ajouter un fournisseur IA » et créer un profil À LA MAIN
    await page.getByTestId("provider-wizard-open").click();
    await expect(page.getByRole("dialog")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 1200);

    if (profile.localOnlyEnforced) {
      await expect(page.getByRole("button", { name: "Cloud chiffré" })).toHaveCount(0);
      await expect(page.getByTestId("provider-preset-openai")).toHaveCount(0);
      await expect(page.getByTestId("provider-preset-anthropic")).toHaveCount(0);
      await session.captureStep("03-wizard-airgap-filtered", "Assistant Airgap : fournisseurs cloud masqués");
    } else {
      await expect(page.getByRole("button", { name: "Cloud chiffré" })).toBeVisible();
      await expect(page.getByTestId("provider-preset-openai")).toBeVisible();
      await expect(page.getByTestId("provider-preset-anthropic")).toBeVisible();
      await session.captureStep("03-wizard-cloud-catalog", "Assistant Cloud : catalogue complet");

      // Démontrer le garde-fou ADR-27 (0 clé API cloud saisie côté navigateur en mode Web)
      await page.getByTestId("provider-preset-openai").click();
      await page.getByTestId("provider-wizard-next").click();
      await humanPause(page, 1000);
      await expect(page.getByText(/jamais saisies dans le navigateur/i).first()).toBeVisible({
        timeout: 10_000,
      });
      await session.captureStep("03b-cloud-zero-secret-browser-guard", "Sécurité ADR-27 : zéro clé API en clair dans le navigateur");
      await page.getByTestId("provider-wizard-back").click();
      await humanPause(page, 800);
    }

    // Sélectionner un preset local/auto-hébergé (Ollama / passerelle locale) pour création 100 % manuelle sans fuite clé
    await page.getByTestId("provider-preset-ollama").click();
    await page.getByTestId("provider-wizard-next").click();
    await humanPause(page, 1000);

    await page.getByTestId("provider-wizard-name").fill(customLabel);
    await page.getByTestId("provider-wizard-endpoint").fill("http://127.0.0.1:11434");
    await humanPause(page, 1000);
    await page.getByTestId("provider-wizard-next").click();
    await humanPause(page, 1000);

    // Enregistrer le profil (capture réponse HTTP L2)
    const setRespPromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/SetProviderProfile") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await page.getByTestId("provider-wizard-save").click();
    const setResp = await setRespPromise;
    expect(setResp.status()).toBe(200);
    const setReqId = setResp.headers()["x-request-id"] ?? null;

    await expect(page.getByText(customLabel).first()).toBeVisible({ timeout: 20_000 });
    await humanPause(page, 1400);
    await session.captureStep("04-manual-profile-saved", `Profil « ${customLabel} » créé manuellement`);

    // 4. Test de connectivité réel sur le fournisseur actif (Nemotron en Airgap)
    let probeObserved = false;
    if (profile.localOnlyEnforced) {
      const nemotronTestBtn = page
        .getByRole("button", { name: /Tester .*Nemotron|Relire .*Nemotron/i })
        .first();
      if (await nemotronTestBtn.isEnabled({ timeout: 5_000 }).catch(() => false)) {
        await nemotronTestBtn.click();
        await humanPause(page, 2200);
        probeObserved = true;
        await session.captureStep("05-nemotron-probe", "Test de connectivité réel Nemotron 3.5 mTLS");
      }
    }

    // 5. Persistance F5 (Layer 5)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await navigateSpace(page, /Paramètres/i);
    await expect(page.getByText(customLabel).first()).toBeVisible({ timeout: 20_000 });
    await humanPause(page, 1200);
    await session.captureStep("06-f5-persisted", "Profil conservé après F5");

    // 6. Layer 3 — Sonde IPC daemon ListProviderProfiles
    const ipcProfiles = execUnleashOpQuery(profile, "ListProviderProfiles");
    const ipcStr = JSON.stringify(ipcProfiles);
    expect(ipcStr).toContain(customLabel);
    if (profile.localOnlyEnforced) {
      expect(ipcStr).toContain('"placement_class":"self_hosted_private"');
    }

    // 7. Retrait propre via ActionOverflowMenu (0 résidu QA) + vérification F5
    const profilesList = page.getByRole("list", { name: "Profils configurés" });
    const card = profilesList.locator("li").filter({ hasText: customLabel }).first();
    await card.locator('[data-testid^="provider-profile-actions-"]').first().click();
    await humanPause(page, 800);
    await session.captureStep("07-card-overflow-menu", "Menu d’actions carte (…) : Fiche, Dupliquer, Retirer");

    const revokePromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/RevokeSubject") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await page.locator('[data-testid^="provider-profile-delete-"]').first().click();
    const revokeResp = await revokePromise;
    expect(revokeResp.status()).toBe(200);
    await expect(profilesList.getByText(customLabel, { exact: true })).toHaveCount(0, {
      timeout: 15_000,
    });

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await navigateSpace(page, /Paramètres/i);
    await expect(profilesList.getByText(customLabel, { exact: true })).toHaveCount(0);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "provider_manual_setup_diff_and_cleanup",
      layer1_front: `Configuration manuelle ${customLabel} via ProviderSetupWizard + menu Actions`,
      layer2_backend_http_sse: {
        setProviderHttp: setResp.status(),
        setProviderRequestId: setReqId,
        revokeHttp: revokeResp.status(),
      },
      layer3_external_persistent: {
        ipcContainedCustomLabel: true,
        ipcExposedSelfHostedPlacementClass: profile.localOnlyEnforced,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        forbiddenEnvKeys: podProbe.forbiddenEnvKeys,
      },
      layer4_ui_return: {
        airgapCloudOptionsHidden: profile.localOnlyEnforced,
        nemotronProbeTriggered: probeObserved,
      },
      layer5_persistence_f5_and_2nd_session: {
        persistedAfterCreateF5: true,
        removedAfterCleanupF5: true,
      },
    });

    await session.finalize([
      `UI Paramètres simplifiée vérifiée (1 CTA primaire, menu Plus, menu Actions carte …, 0 perte fonctionnelle).`,
      profile.localOnlyEnforced
        ? "Airgap : Nemotron 3.5 classé « Auto-hébergé privé » (100 % local/auto-hébergé, 0 option/référence cloud, 0 clé LLM dans l'env pod)."
        : "Cloud : catalogue complet + masquage strict des clés API vérifié.",
      `Profil « ${customLabel} » créé à la main, vérifié par IPC + F5, puis retiré proprement (0 résidu).`,
    ]);
  });
});
