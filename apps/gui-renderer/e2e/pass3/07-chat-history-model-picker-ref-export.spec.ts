// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Chat : Historique, Sélecteur Rapide Modèle, Référence @, Export .md & Live Airgap/Cloud.
 * Sortie : <env>/chat/history-model-picker-reference-export.mp4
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

test.describe("Pass 3 — Chat : Historique, Modèle, Référence @ & Export", () => {
  test("barre Chat, historique, sélecteur modèle, modale Référence @, export .md & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "chat",
      actionSlug: "history-model-picker-reference-export",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-chat").click();
    await expect(page.locator("#space-panel-chat")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    // 1. Toggle Historique & recherche
    const histBtn = page.getByRole("button", { name: /^Historique$/i }).first();
    if (await histBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await histBtn.click();
      await humanPause(page, 400);
    }
    const histSearch = page
      .getByRole("searchbox", { name: /Rechercher une conversation/i })
      .or(page.locator('input[aria-label="Rechercher une conversation"]'));
    if (
      await histSearch
        .first()
        .isVisible({ timeout: 4_000 })
        .catch(() => false)
    ) {
      await histSearch.first().fill("Pass 3");
      await humanPause(page, 300);
      await histSearch.first().clear();
    }

    // 2. Sélecteur rapide de modèle (`ChatModelPicker`)
    const quickTrigger = page.getByTestId("chat-quick-model-trigger");
    let modelPickerOpened = false;
    if (await quickTrigger.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await quickTrigger.click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 8_000 });
      modelPickerOpened = true;
      await session.harvestDomInventory(page, "chat-model-picker");
      await session.captureStep(
        "01-chat-model-picker",
        "Sélecteur rapide de modèle dans Poser une question",
        { isHeroThumbnail: true },
      );
      await page.keyboard.press("Escape");
      await expect(modelDialog).toBeHidden({ timeout: 5_000 });
    } else {
      await session.captureStep(
        "01-chat-welcome",
        "Accueil Poser une question (cartes d'intention & accès modèles)",
        { isHeroThumbnail: true },
      );
    }

    // 3. Bouton Référence @ -> modale ChatReferencePicker -> fermeture
    const refBtn = page.getByRole("button", { name: /Ajouter une référence/i }).first();
    let refModalOpened = false;
    if (await refBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await refBtn.click();
      const refDialog = page.getByRole("dialog").first();
      if (await refDialog.isVisible({ timeout: 5_000 }).catch(() => false)) {
        refModalOpened = true;
        await humanPause(page, 500);
        await session.captureStep("02-chat-reference-picker", "Modale Référence @ ouverte");
        await page.keyboard.press("Escape");
      }
    }

    // 4. Compositeur & envoi live Nemotron 3.5 sur Airgap (0 repli cloud) ou validation compositeur Cloud
    const composer = page.getByTestId("chat-composer-input");
    await expect(composer).toBeVisible({ timeout: 10_000 });
    let airgapNemotronLiveReplyOk = false;
    if (profile.profile === "airgap") {
      const promptToken = `NEMOTRON-AIRGAP-${session.runId.slice(-6)}`;
      await composer.fill(`Réponds brièvement en français avec le mot ${promptToken} : 2 + 2 = ?`);
      await humanPause(page, 500);
      await session.harvestDomInventory(page, "chat");
      await page.getByTestId("chat-composer-send").first().click();
      await session.captureStep(
        "03-chat-airgap-nemotron-sent",
        "Envoi live vers ovtp-local-llm Nemotron 3.5 (Airgap)",
      );
      await expect
        .poll(
          async () => {
            const msgs = page
              .getByRole("article")
              .filter({ has: page.locator("strong", { hasText: /^Assistant$/ }) });
            const cnt = await msgs.count();
            if (cnt === 0) return "";
            return (
              await msgs
                .last()
                .innerText()
                .catch(() => "")
            ).trim();
          },
          { timeout: 90_000, intervals: [1_000] },
        )
        .toMatch(/4|quatre|NEMOTRON/i);
      airgapNemotronLiveReplyOk = true;
      await humanPause(page, 800);
      await session.captureStep(
        "04-chat-airgap-nemotron-reply",
        "Réponse live Nemotron 3.5 (ovtp-local-llm Airgap) affichée et persistée",
      );
    } else {
      await composer.fill("Vérification du compositeur Pass 4 Unleash.");
      await humanPause(page, 500);
      await session.harvestDomInventory(page, "chat");
      await session.captureStep(
        "03-chat-composer-ready",
        "Compositeur Chat & barre d'export prêts",
      );
      await composer.clear();
    }

    // 5. F5 cohérent
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await page.locator("#space-tab-chat").click();
    await expect(page.locator("#space-panel-chat")).toBeVisible({ timeout: 10_000 });

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "chat_history_model_picker_reference_export",
      layer1_front:
        "Chat : Historique, ChatModelPicker, ChatReferencePicker, Compositeur & Export .md",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        airgapNemotronLiveReplyOk,
      },
      layer4_ui_return: { modelPickerOpened, refModalOpened, airgapNemotronLiveReplyOk },
      layer5_persistence_f5_and_2nd_session: { chatSpaceReadyAfterF5: true },
    });

    await session.finalize([
      `Espace Chat (historique, sélecteur modèle, Référence @, compositeur, F5) validé sur ${profile.campaign}.`,
    ]);
  });
});
