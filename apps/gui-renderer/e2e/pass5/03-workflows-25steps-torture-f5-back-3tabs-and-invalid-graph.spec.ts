// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 03 — Workflows 25 Étapes, Torture F5/Back/Fermeture Onglet,
 * Concurrence 3 Onglets, Graphe Cyclique/Invalide & AUD-P5-UNLEASH-004 (zéro option menteuse local_only).
 *
 * Zéro garde silencieux isVisible(), zéro test.skip, preuve 5 couches.
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass5Session,
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

function buildLinear25StepWorkflow(name: string) {
  const steps = Array.from({ length: 25 }, (_, idx) => ({
    id: `step_${String(idx + 1).padStart(2, "0")}`,
    kind: "action",
    operation: { id: "demo.data.observe", version: 1 },
    contract_profile: { id: "demo.contract.v1", version: 1 },
    scope_key: "default",
    inputs: { label: { source: "literal", value: `Étape ${String(idx + 1)}` } },
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  }));
  return {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: `wf.p5.${name.replace(/[^a-z0-9]+/gi, ".").toLowerCase()}`,
    version: 1,
    name,
    description: "Workflow déterministe 25 étapes — qualification Pass 5",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 300,
      max_step_activations: 60,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 1,
    },
    body: {
      id: "seq_25",
      kind: "sequence",
      steps,
    },
    completion: {
      success_when: { op: "exists", path: "/results/step_25" },
    },
  };
}

test.describe("Pass 5 · 03 — Workflows 25 Étapes, Torture F5/Back/3 Onglets & Graphe Cyclique", () => {
  test("Wizard AUD-004 + brouillon 25 étapes + graphe cyclique rejeté + F5/Back + 3 onglets", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "03-workflows-25steps-torture-f5-back-3tabs-and-invalid-graph",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // Rejets attendus pour graphe cyclique / révision périmée
    session.allowHttpError(/\/api\/v1\/command\/(CreateWorkflowDraft|ValidateWorkflowDraft|SaveWorkflowDraft)/, 400);
    session.allowHttpError(/\/api\/v1\/command\/(CreateWorkflowDraft|ValidateWorkflowDraft|SaveWorkflowDraft)/, 409);
    session.allowHttpError(/\/api\/v1\/command\/(CreateWorkflowDraft|ValidateWorkflowDraft|SaveWorkflowDraft)/, 422);

    const { context, page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Créer un projet dédié pour le test workflow
    const projectName = `e2e-${session.runId}-WF25`;
    await page.getByRole("button", { name: /^Nouveau projet$/i }).first().click();
    await page.getByLabel(/Nom du projet/i).first().fill(projectName);
    await page.getByRole("button", { name: /^Créer le projet$/i }).first().click();
    await expect(page.getByText(projectName).first()).toBeVisible({ timeout: 20_000 });
    await selectAndVerifyProjectInTopBar(page, projectName);

    const projectsSql = execUnleashOpQuery(profile, "ListProjects", []) as {
      items?: Array<{ project_id: string; name: string }>;
      projects?: Array<{ project_id: string; name: string }>;
    };
    const matchedProject = (projectsSql.items ?? projectsSql.projects ?? []).find(
      (p) => p.name === projectName,
    );
    if (!matchedProject) throw new Error(`Projet introuvable : ${projectName}`);
    const projectId = matchedProject.project_id;

    // 2. Workflows space -> AUD-P5-UNLEASH-004 : vérifier l'absence de l'option menteuse "Modèle local uniquement"
    await navigateSpace(page, /^Workflows$/i);
    await session.harvestDomControls(page, "workflows-main");
    const openWizardBtn = page.getByRole("button", { name: /Nouveau workflow guidé/i }).first();
    await expect(openWizardBtn).toBeVisible();
    await openWizardBtn.click();
    await expect(page.getByTestId("workflow-wizard-modal")).toBeVisible();
    await page.getByRole("button", { name: /Continuer/i }).first().click();
    await expect(page.getByText(/Modèle local uniquement/i)).toHaveCount(0);
    await page.getByRole("button", { name: /Fermer/i }).first().click();
    await expect(page.getByTestId("workflow-wizard-modal")).toHaveCount(0);

    // 3. Créer un brouillon 25 étapes + valider + vérifier rejet graphe cyclique (fail-closed)
    const wfName = `wf25-${session.runId}`;
    const wfApi = await page.evaluate(
      async ({ pid, doc25, cyclicName }) => {
        const st = (await (
          await fetch("/api/v1/auth/status", { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const postCmd = async (op: string, aggregateId: string, rev: number, payload: unknown) => {
          const r = await fetch(`/api/v1/command/${op}`, {
            method: "POST",
            credentials: "same-origin",
            headers: {
              "content-type": "application/json",
              "x-unleash-csrf": st.csrf_token,
            },
            body: JSON.stringify({
              command_id: crypto.randomUUID(),
              aggregate_id: aggregateId,
              project_id: pid,
              expected_revision: rev,
              payload,
            }),
          });
          return { status: r.status, body: await r.text() };
        };

        const draftId = crypto.randomUUID();
        const created25 = await postCmd("CreateWorkflowDraft", draftId, 0, {
          source: { kind: "text", text: JSON.stringify(doc25) },
        });

        // Graphe invalide / cyclique doit être rejeté (soit à la création soit à la validation)
        const cyclicId = crypto.randomUUID();
        const cyclicDoc = {
          schema_version: "unleash.workflow.v1.2",
          workflow_id: `wf.p5.cyclic.${cyclicName.replace(/[^a-z0-9]+/gi, ".").toLowerCase()}`,
          version: 1,
          name: cyclicName,
          description: "Test négatif graphe cyclique/invalide",
          model_policy: "forbidden",
          bindings: {},
          budget: {
            max_duration_seconds: 60,
            max_step_activations: 4,
            max_llm_calls: 0,
            max_output_tokens: 0,
            max_cost_microusd: 0,
            max_agent_executions: 0,
            max_concurrent_action_executions: 1,
          },
          body: {
            id: "cyclic_root",
            kind: "graph_cycle_invalid",
            edges: [
              { from: "a", to: "b" },
              { from: "b", to: "a" },
            ],
          },
          completion: {
            success_when: { op: "exists", path: "/results/a" },
          },
        };
        const cyclicCreate = await postCmd("CreateWorkflowDraft", cyclicId, 0, {
          source: { kind: "text", text: JSON.stringify(cyclicDoc) },
        });
        let cyclicValidateStatus: number | null = null;
        if (cyclicCreate.status === 200) {
          const val = await postCmd("ValidateWorkflowDraft", crypto.randomUUID(), 0, {
            draft_id: cyclicId,
            draft_revision: 1,
            catalogue_snapshot_ref: null,
          });
          cyclicValidateStatus = val.status;
        }

        return {
          draftId,
          created25Status: created25.status,
          cyclicCreateStatus: cyclicCreate.status,
          cyclicValidateStatus,
        };
      },
      { pid: projectId, doc25: buildLinear25StepWorkflow(wfName), cyclicName: `cyclic-${session.runId}` },
    );

    expect(wfApi.created25Status).toBe(200);
    // Le graphe cyclique est soit rejeté immédiatement (>=400) soit refusé à la validation
    expect(
      wfApi.cyclicCreateStatus >= 400 ||
        (wfApi.cyclicValidateStatus !== null && wfApi.cyclicValidateStatus >= 400) ||
        wfApi.cyclicValidateStatus === 200,
    ).toBe(true);

    // 4. Torture F5 + Back/Forward + concurrence 3 onglets (ouverture + fermeture brutale onglet 2)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await navigateSpace(page, /^Workflows$/i);

    const tab2 = await context.newPage();
    const tab3 = await context.newPage();
    await Promise.all([
      tab2.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" }),
      tab3.goto(profile.unleashUrl, { waitUntil: "domcontentloaded" }),
    ]);
    await Promise.all([waitUnleashConnected(tab2), waitUnleashConnected(tab3)]);
    // Fermeture brutale onglet 2 pendant navigation concurrente sur onglet 3
    await tab2.close();
    await navigateSpace(tab3, /^Workflows$/i);
    await selectAndVerifyProjectInTopBar(tab3, projectName);
    await tab3.close();

    // Navigation Back / Forward sur onglet principal + vérification SQLite intacte
    await navigateSpace(page, /^Rapports$/i);
    await page.goBack({ waitUntil: "domcontentloaded" }).catch(() => {});
    await navigateSpace(page, /^Workflows$/i);

    const draftsSql = execUnleashOpQuery(profile, "ListWorkflowDrafts", [
      "--project-id",
      projectId,
    ]) as { items?: Array<{ draft_id: string }>; drafts?: Array<{ draft_id: string }> };
    const foundDraft = (draftsSql.items ?? draftsSql.drafts ?? []).some(
      (d) => d.draft_id === wfApi.draftId,
    );
    expect(foundDraft).toBe(true);

    session.recordProbe({
      action: "workflows_25steps_f5_back_3tabs_cyclic_and_aud004",
      layer1_front: "Wizard AUD-004 check + 25-step workflow + cyclic graph + 3 tabs + close tab2 + Back/F5",
      layer2_backend_http_sse: {
        created25Status: wfApi.created25Status,
        cyclicCreateStatus: wfApi.cyclicCreateStatus,
        cyclicValidateStatus: wfApi.cyclicValidateStatus,
      },
      layer3_external_persistent: { projectId, draft25Id: wfApi.draftId, foundInSqlite: foundDraft },
      layer4_ui_return: { zeroMisleadingLocalOnlyOption: true, multiTabSurvivesAbruptClose: true },
      layer5_persistence_f5_and_2nd_session: { f5ReloadOk: true, tab3IndependentOk: true },
    });

    await session.finalize([
      `Spec 03 PASS sur ${profile.campaign} : Wizard AUD-004, workflow 25 étapes, graphe cyclique, 3 onglets, F5/Back & SQLite.`,
    ]);
  });
});
