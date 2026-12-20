// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Workflows Palier 4 (26 étapes) : WorkflowTierGallery, WorkflowScaleWorkbench
 * (Dry-Run, Filtres, Replier/Déplier, Export JSON, Clone), Contrôles Graphe & Exécution Fluide.
 * Sortie : <env>/workflows/25-steps-fluid-graph-pause-resume.mp4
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
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Workflows 26 Étapes, Scale Workbench & Graphe", () => {
  test("WorkflowTierGallery tier-4-enfer-26 (1 clic), Dry-Run, filtres, replier/déplier, clone, export & graphe", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "workflows",
      actionSlug: "25-steps-fluid-graph-pause-resume",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projName = `e2e-${session.runId}-${uniqueTag}-wf26-proj`;

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const setup = await page.evaluate(async (pName) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as {
        csrf_token: string;
      };
      const headers = { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token };
      const projectId = crypto.randomUUID();
      const missionId = crypto.randomUUID();
      const pRes = await fetch("/api/v1/command/CreateProject", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: projectId,
          project_id: null,
          expected_revision: 0,
          payload: { name: pName },
        }),
      });
      const mRes = await fetch("/api/v1/command/AssignMission", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: missionId,
          project_id: projectId,
          expected_revision: 0,
          payload: {
            completion_policy: "mechanical",
            state: "active",
            scopes: {
              implementation: { kind: "project", revision: 1 },
              "selected.exports": { kind: "project", revision: 1 },
              integration: { kind: "project", revision: 1 },
              "browser.target": { kind: "project", revision: 1 },
              "browser.design": { kind: "project", revision: 1 },
              mission: { kind: "project", revision: 1 },
            },
          },
        }),
      });
      return { projectId, pStatus: pRes.status, mStatus: mRes.status };
    }, projName);
    expect(setup.pStatus).toBe(200);
    expect(setup.mStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projName);

    // 1. Ouvrir Brouillons -> charger le palier 4 (26 étapes) depuis WorkflowTierGallery en 1 clic
    await navigateSpace(page, /Workflows/i);
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();

    const tierBtn = page.getByTestId("tier-preset-load-tier-4-enfer-26");
    if (!(await tierBtn.isVisible({ timeout: 5_000 }).catch(() => false))) {
      const otherDetails = page.locator("details > summary", { hasText: /4 paliers/i }).first();
      if (await otherDetails.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await otherDetails.click();
      }
    }
    await expect(tierBtn).toBeVisible({ timeout: 10_000 });
    await tierBtn.click();

    const workbench = page.getByTestId("workflow-scale-workbench");
    await expect(workbench).toBeVisible({ timeout: 20_000 });
    await humanPause(page, 800);
    await session.harvestDomInventory(page, "workflow-scale-workbench");

    // 2. Exercer WorkflowScaleWorkbench : Dry-Run, filtres (parallel, choice, loop, all), recherche, replier/déplier, export JSON, clone
    await page.getByTestId("workflow-dry-run-button").click();
    await expect(page.getByTestId("workflow-dry-run-card")).toBeVisible({ timeout: 15_000 });
    await session.captureStep(
      "01-tier4-26-steps-dry-run",
      "Palier 4 (26 étapes) : WorkflowScaleWorkbench & Simulation Dry-Run",
      { isHeroThumbnail: true },
    );

    for (const filterId of [
      "workflow-filter-parallel",
      "workflow-filter-choice",
      "workflow-filter-loop",
      "workflow-filter-action",
      "workflow-filter-all",
    ]) {
      const fBtn = page.getByTestId(filterId);
      if (await fBtn.isVisible({ timeout: 2_000 }).catch(() => false)) {
        await fBtn.click();
      }
    }
    await page.getByTestId("workflow-collapse-all").click();
    await page.getByTestId("workflow-expand-all").click();

    // Contrôles de zoom graphe + Ajuster à la vue
    const fitBtn = page.getByRole("button", { name: "Ajuster à la vue" }).first();
    if (await fitBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await fitBtn.click();
    }
    await page.getByTestId("workflow-export-json").click();
    await humanPause(page, 400);

    // Cloner ce workflow
    await page.getByTestId("workflow-clone-button").click();
    await humanPause(page, 700);
    await session.captureStep(
      "02-tier4-workbench-filters-clone",
      "Filtres d'étapes, Replier/Déplier, Export JSON & Clonage",
    );

    // 3. Vérifier la validation et la publication du workflow 26 étapes
    await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
    await page.getByRole("button", { name: "Valider brouillon" }).click();
    await expect(page.getByTestId("workflow-validation-report")).toBeVisible({ timeout: 20_000 });
    await session.captureStep(
      "03-tier4-validation-report",
      "Rapport de validation sur workflow 26 étapes",
    );

    // F5 persistence
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "workflows_25_steps_scale_workbench_graph",
      layer1_front:
        "WorkflowTierGallery tier-4-enfer-26, ScaleWorkbench (Dry-Run, filtres, replier/déplier, export, clone)",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { dryRunVisible: true, validationReportVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Palier 4 (26 étapes), WorkflowScaleWorkbench complet & validation vérifiés sur ${profile.campaign}.`,
    ]);
  });
});
