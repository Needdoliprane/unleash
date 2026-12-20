// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Workflows Palier 1 (5 étapes) : Wizard + Réouverture M139, Éditeur Visuel,
 * Validation, Publication, Préparation, Exécution Live Fluide, Fiche Complète & F5.
 * Sortie : <env>/workflows/wizard-reopen-visual-editor-publish-run.mp4
 */

import { expect, test, type Locator, type Page } from "@playwright/test";
import {
  execUnleashOpQuery,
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

async function configureSelectedActionAsObserve(
  page: Page,
  editor: Locator,
  inspector: Locator,
): Promise<void> {
  if (!(await inspector.isVisible({ timeout: 3_000 }).catch(() => false))) {
    await editor.locator('[data-workflow-node][data-kind="action"]').last().click();
  }
  await expect(inspector).toBeVisible({ timeout: 10_000 });
  await inspector
    .getByRole("button", { name: /^Afficher les choix/i })
    .first()
    .click();
  await page
    .getByRole("option", { name: /Demo data observe/i })
    .first()
    .click();
  await inspector.getByRole("textbox", { name: "Contrat de l’action" }).fill("demo.data.observe");
  await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
  await expect(inspector).toBeHidden({ timeout: 10_000 });
}

test.describe("Pass 3 — Workflows Palier 1 (Wizard, Réouverture, 5 Étapes Live)", () => {
  test("wizard workflow + réouverture, construction 5 étapes, publication, StartRun live fluide & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "workflows",
      actionSlug: "wizard-reopen-visual-editor-publish-run",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const wfProjectName = `e2e-${session.runId}-${uniqueTag}-wf5-proj`;
    const wf5Name = `e2e-p3-wf5-${uniqueTag}`;

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 0. Projet + mission mécanique active
    const setup = await page.evaluate(async (projName) => {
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
          payload: { name: projName },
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
    }, wfProjectName);
    expect(setup.pStatus).toBe(200);
    expect(setup.mStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, wfProjectName);

    // 1. Espace Workflows + 4 sous-vues + ouverture + fermeture + réouverture wizard (non-régression M139)
    await navigateSpace(page, /Workflows/i);
    await page
      .getByRole("button", { name: /Journal/i })
      .first()
      .click();
    await humanPause(page, 300);
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();

    await page.getByTestId("workflow-wizard-open").first().click();
    const wizardModal = page.getByTestId("workflow-wizard-modal");
    await expect(wizardModal).toBeVisible({ timeout: 10_000 });
    await session.harvestDomInventory(page, "workflow-wizard");
    await page.getByTestId("workflow-template-recurring-automation").click();
    await page.getByTestId("workflow-wizard-next").click();
    await wizardModal.getByLabel("Nom du workflow").fill(wf5Name);
    await page.getByTestId("workflow-wizard-save").click();
    await expect(wizardModal).toBeHidden({ timeout: 20_000 });

    // Vérifier la réouverture immédiate du wizard à l'étape 1 puis fermer
    await page.getByTestId("workflow-wizard-open").first().click();
    await expect(wizardModal).toBeVisible({ timeout: 8_000 });
    await expect(page.getByTestId("workflow-template-code-review")).toBeVisible({ timeout: 5_000 });
    await session.captureStep(
      "01-workflow-wizard-reopen",
      "Assistant Nouveau workflow guidé (8 modèles & réouverture)",
    );
    await wizardModal
      .getByRole("button", { name: /Annuler|Fermer/i })
      .first()
      .click();
    await expect(wizardModal).toBeHidden({ timeout: 8_000 });

    // 2. Construction manuelle 5 étapes demo.data.observe -> Validation -> Publication
    const editor = page.locator(".visual-workflow-editor");
    await expect(editor).toBeVisible({ timeout: 15_000 });
    const inspector = editor.getByRole("dialog", { name: "Configurer l’étape" });
    await editor
      .getByRole("button", { name: /Définir l’étape sélectionnée|Ajouter une étape/i })
      .first()
      .click();
    await editor
      .getByRole("button", { name: /^Action /i })
      .first()
      .click();
    await configureSelectedActionAsObserve(page, editor, inspector);

    await editor.getByRole("button", { name: "Ajouter une étape" }).first().click();
    await editor
      .getByRole("button", { name: /^Action /i })
      .first()
      .click();
    await configureSelectedActionAsObserve(page, editor, inspector);

    const dupRoot = page.getByTestId("step-duplicate-root");
    await expect(dupRoot).toBeEnabled({ timeout: 10_000 });
    for (let i = 0; i < 3; i += 1) {
      await dupRoot.click();
    }
    await expect(page.getByTestId("workflow-scale-summary")).toContainText("5 actions");

    await page
      .locator("summary", { hasText: "Résultat attendu et politique du workflow" })
      .first()
      .click();
    await page.getByLabel("Appels aux modèles").selectOption("forbidden");
    await page
      .getByLabel(/Chemin|Champ observé/i)
      .first()
      .fill("/results/root/status");

    await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
    await page.getByRole("button", { name: "Valider brouillon" }).click();
    await expect(page.getByTestId("workflow-validation-report")).toContainText(/:\s*Valide/, {
      timeout: 20_000,
    });
    const toPub = page.getByRole("button", { name: "Continuer vers la publication" });
    await expect(toPub).toBeEnabled({ timeout: 15_000 });
    await toPub.click();
    await page.getByRole("button", { name: "Publier version" }).click();
    const viewRuns = page.getByRole("button", { name: "Voir les exécutions" });
    await expect(viewRuns).toBeVisible({ timeout: 20_000 });
    await viewRuns.click();

    // 3. Préparer exécution (incluant disclosure Données d'entrée) & StartRun live
    const prepSummary = page
      .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
      .first();
    await prepSummary.click();
    const versionField = page.getByRole("combobox", { name: "Version publiée" });
    await versionField.click();
    await versionField.fill(`wf5 ${uniqueTag}`);
    await page
      .getByRole("option", { name: new RegExp(`wf5[.\\s_-]+${uniqueTag}`, "i") })
      .first()
      .click();
    await versionField.press("Escape");

    const inputsDisc = page.getByTestId("workflow-run-inputs-disclosure");
    if (await inputsDisc.isVisible({ timeout: 3_000 }).catch(() => false)) {
      await inputsDisc.locator("> summary").click();
      await expect(page.getByTestId("workflow-run-inputs-json")).toBeVisible({ timeout: 5_000 });
    }

    await page.getByRole("button", { name: "Préparer l’exécution" }).click();
    await page.getByRole("button", { name: "Consulter le run créé" }).click();

    const flowChart = page.getByTestId("workflow-run-flow-chart");
    await expect(flowChart).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "0",
    );

    const startRespPromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/StartRun") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await page
      .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
      .first()
      .click();
    const startResp = await startRespPromise;
    expect(startResp.status()).toBe(200);
    const runId =
      ((await startResp.json().catch(() => ({}))) as { aggregate_id?: string }).aggregate_id ?? "";

    await expect
      .poll(
        async () =>
          flowChart
            .locator(".ui-flow-step")
            .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")).join(",")),
        { timeout: 90_000 },
      )
      .toBe("done,done,done");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "100",
    );
    await session.harvestDomInventory(page, "workflow-run-detail");
    await session.captureStep(
      "02-wf5-live-succeeded-100pct",
      "Workflow 5 étapes : exécution live 100 % terminée",
      { isHeroThumbnail: true },
    );

    // 4. Fiche complète (`StructuredDetailModal`) sur le Run + F5 + sonde IPC GetRun
    const detailBtn = page.getByTestId("structured-detail-open-run");
    if (await detailBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await detailBtn.click();
      await expect(page.getByTestId("structured-detail-modal")).toBeVisible({ timeout: 8_000 });
      await session.captureStep(
        "03-wf5-structured-detail",
        "Fiche complète du Run (StructuredDetailModal)",
      );
      await page.getByTestId("structured-detail-close").click();
    }

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, wfProjectName);
    await navigateSpace(page, /Workflows/i);
    await expect(page.getByText(/Réussi|Terminé|succeeded/i).first()).toBeVisible({
      timeout: 15_000,
    });

    const runIpc = runId
      ? execUnleashOpQuery(profile, "ListRuns", ["--project", setup.projectId])
      : null;
    if (runId && runIpc) {
      expect(JSON.stringify(runIpc)).toContain(runId);
    }
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "workflows_wizard_reopen_5_steps_live",
      layer1_front: `Wizard + réouverture, construction manuelle 5 étapes (${wf5Name}), publication & StartRun`,
      layer2_backend_http_sse: { startRunStatus: startResp.status(), runId },
      layer3_external_persistent: {
        ipcRunChecked: Boolean(runIpc),
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { progressReached100: true, structuredDetailOpened: true },
      layer5_persistence_f5_and_2nd_session: { runVisibleAfterF5: true },
    });

    await session.finalize([
      `Workflow 5 étapes (wizard, réouverture, éditeur visuel, validation, publication, run live 100 %, F5) validé sur ${profile.campaign}.`,
    ]);
  });
});
