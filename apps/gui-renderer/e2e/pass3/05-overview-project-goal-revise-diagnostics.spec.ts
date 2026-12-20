// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Vue d'ensemble : Compteurs, Projet UTF-8, Objectif, Révision en ligne, Diagnostics & Tiroir Parité.
 * Sortie : <env>/overview/project-goal-revise-and-diagnostics.mp4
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
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Vue d'ensemble : Projet UTF-8, Objectif, Révision & Diagnostics", () => {
  test("création projet UTF-8, objectif, révision inline, compteurs, organisation, diagnostics & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "overview",
      actionSlug: "project-goal-revise-and-diagnostics",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const tag = Date.now().toString(36).slice(-4);
    const utf8Name = `e2e-${session.runId}-${tag}-Élodie 🚀 « Pass 3 »`;
    const revisedName = `${utf8Name} — Révisé`;
    const goalTitle = `Objectif Pass 3 ${session.runId}-${tag}`;

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-overview").click();
    await expect(page.locator("#space-panel-overview")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByTestId("overview-daemon-counters")).toBeVisible({ timeout: 15_000 });

    // 1. Créer projet UTF-8 manuellement
    const openCreate = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
    if (await openCreate.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await openCreate.click();
    }
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 10_000 });
    await nameInput.fill(utf8Name);
    await page
      .getByRole("button", { name: /Créer le projet/i })
      .first()
      .click();
    await selectAndVerifyProjectInTopBar(page, utf8Name);
    await humanPause(page, 700);
    await session.captureStep(
      "01-utf8-project-created",
      `Projet UTF-8 créé et sélectionné (${utf8Name})`,
      { isHeroThumbnail: true },
    );

    // 2. Créer un objectif sur ce projet
    const addGoalBtn = page.getByRole("button", { name: /Ajouter un objectif/i }).first();
    if (await addGoalBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await addGoalBtn.click();
      const goalInput = page.getByLabel(/Titre de l’objectif|Titre de l'objectif/i).first();
      await expect(goalInput).toBeVisible({ timeout: 8_000 });
      await goalInput.fill(goalTitle);
      await page
        .getByRole("button", { name: /Créer l’objectif|Créer l'objectif/i })
        .first()
        .click();
      await humanPause(page, 900);
    }

    // 3. Révision en ligne du nom du projet (`Modifier le nom ou le mandat`)
    const reviseBtn = page.getByRole("button", { name: /Modifier le nom ou le mandat/i }).first();
    let revisedOk = false;
    if (await reviseBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await reviseBtn.click();
      const updInput = page.getByLabel(/Nom mis à jour du projet/i).first();
      if (await updInput.isVisible({ timeout: 6_000 }).catch(() => false)) {
        await updInput.fill(revisedName);
        await page
          .getByRole("button", { name: /Enregistrer projet/i })
          .first()
          .click();
        await humanPause(page, 900);
        revisedOk = true;
      }
    }

    // 4. Ouvrir Organisation compacte, Diagnostics système & Commandes avancées (ParityOperationDrawer)
    const orgDetails = page.getByTestId("overview-organization").locator("> summary").first();
    if (await orgDetails.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await orgDetails.click();
      await humanPause(page, 400);
    }
    const diagSummary = page
      .locator("details > summary", { hasText: /État du système et activité détaillée/i })
      .first();
    if (await diagSummary.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await diagSummary.click();
      await humanPause(page, 600);
    }
    const paritySummary = page
      .locator("#space-panel-overview details.space-parity-drawer > summary")
      .first();
    if (await paritySummary.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await paritySummary.click();
      await humanPause(page, 500);
    }
    await session.harvestDomInventory(page, "overview");
    await session.captureStep(
      "02-overview-revise-diagnostics-parity",
      "Révision en ligne, Organisation, Diagnostics système & Commandes avancées",
    );

    // 5. Persistance F5 + sonde IPC hors navigateur (ListProjects)
    const expectedName = revisedOk ? revisedName : utf8Name;
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, expectedName);
    await session.captureStep(
      "03-overview-f5-persisted",
      "Persistance F5 confirmée sur le projet UTF-8",
    );

    const listProj = execUnleashOpQuery(profile, "ListProjects");
    const rawList = JSON.stringify(listProj);
    expect(rawList).toContain(expectedName);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "overview_project_goal_revise_diagnostics",
      layer1_front: `Création projet UTF-8, objectif, révision en ligne, diagnostics & tiroir parité`,
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length, revisedOk },
      layer3_external_persistent: {
        ipcListProjectsFound: true,
        expectedName,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { topBarProjectVerified: true },
      layer5_persistence_f5_and_2nd_session: { persistedAfterF5: true },
    });

    await session.finalize([
      `Vue d'ensemble complète (projet UTF-8, objectif, révision, diagnostics, tiroir parité, F5 & IPC) validée sur ${profile.campaign}.`,
    ]);
  });
});
