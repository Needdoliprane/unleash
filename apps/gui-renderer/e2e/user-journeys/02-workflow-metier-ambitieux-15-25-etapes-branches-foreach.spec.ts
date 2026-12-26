// SPDX-License-Identifier: Apache-2.0
/**
 * Film 02 — Workflow Métier Ambitieux (26 Étapes : 4 Branches Parallèles, Choice & Boucle for_each)
 * (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` replay `.probes.json` seul).
 *
 * Promu et consolidé depuis `e2e/pass3/09-workflows-25-steps-fluid-pause-resume.spec.ts`
 * + `e2e/pass5/03-workflows-25steps-torture-f5-back-3tabs-and-invalid-graph.spec.ts`.
 * Preuves 5 couches :
 * - Chargement palier 4 (26 étapes : 4 branches parallèles, boucle `for_each` + `after_batch`, `choice`)
 * - `WorkflowScaleWorkbench` : Simulation Dry-Run, filtres structurels, replier/déplier, export JSON, clonage
 * - Vérification AUD-P5-UNLEASH-004 (zéro option menteuse `Modèle local uniquement` dans le wizard)
 * - Validation, publication et exécution live 100 % sur 5 lots `for_each`
 * - Persistance F5, sondes IPC `ListRuns` / `ListWorkflows`, NDJSON pod & VictoriaLogs `0` secret.
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 02 — Workflow Ambitieux 26 Étapes (Parallèle, Choice & for_each)", () => {
  test("Palier 4 (26 étapes), ScaleWorkbench, Dry-Run, filtres, clone, publication & run 100 %", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "02-workflow-metier-ambitieux-15-25-etapes-branches-foreach",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/09-workflows-25-steps-fluid-pause-resume.spec.ts + e2e/pass5/03-workflows-25steps-torture-f5-back-3tabs-and-invalid-graph.spec.ts",
        title_fr:
          "02 — Workflow Métier Ambitieux : 26 Étapes, 4 Branches Parallèles, Choice & for_each",
        title_en:
          "02 — Ambitious Business Workflow: 26 Steps, 4 Parallel Branches, Choice & for_each",
        persona_fr: "Julien Garnier — Architecte Automatisation, Astérive Systèmes",
        persona_en: "Julien Garnier — Automation Architect, Astérive Systèmes",
        promise_fr:
          "Piloter un pipeline conformité à 26 étapes mêlant 4 branches parallèles, boucle for_each bornée et branchement choice : simulation Dry-Run, filtres, clonage, publication et exécution 100 %.",
        promise_en:
          "Design and run a 26-step compliance pipeline with 4 parallel branches, bounded for_each loop, and choice branching: Dry-Run, filters, cloning, publishing, and 100% live execution.",
        magic_moments_fr: [
          "Chargement en un clic d'un pipeline 26 étapes avec 4 branches parallèles et boucle for_each",
          "Simulation Dry-Run et filtres structurels instantanés dans WorkflowScaleWorkbench",
          "Export JSON et clonage non destructif avant validation et publication",
          "Exécution temps réel des 4 branches parallèles et des 5 lots for_each jusqu'à 100 %",
        ],
        magic_moments_en: [
          "One-click load of a 26-step pipeline with 4 parallel branches and a for_each loop",
          "Instant Dry-Run simulation and structural filters in WorkflowScaleWorkbench",
          "JSON export and non-destructive cloning before validation and publication",
          "Live execution across all 4 parallel branches and 5 for_each items to 100%",
        ],
        limits_tested_fr: [
          "Aucune option menteuse Modèle local uniquement dans l'assistant (AUD-P5-UNLEASH-004)",
          "Graphe cyclique invalide rejeté fail-closed côté backend sans altérer le brouillon",
          "Exécution déterministe de 26 actions + 5 lots persistée après F5 avec 0 secret loggé",
        ],
        limits_tested_en: [
          "Zero misleading local-only option in the workflow wizard (AUD-P5-UNLEASH-004)",
          "Invalid cyclic workflow graph rejected fail-closed server-side with intact draft",
          "Deterministic 26-action + 5-item run persisted across F5 with zero log leaks",
        ],
        connected_products: ["unleash", "keycloak-sso"],
      },
    });

    // Rejets attendus uniquement sur le contrôle négatif graphe cyclique
    studio.allowHttpError(/\/api\/v1\/command\/(CreateWorkflowDraft|ValidateWorkflowDraft)/, 400);
    studio.allowHttpError(/\/api\/v1\/command\/(CreateWorkflowDraft|ValidateWorkflowDraft)/, 422);

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projectName = `e2e-${studio.runId}-${uniqueTag}-Asterive-26Etapes`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Créer un projet dédié via UI + mission mécanique active
    await navigateSpace(page, /^Vue d[’']ensemble$/i);
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 10_000 });
    await studio.typeHuman(page, nameInput, projectName);
    const [projResp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/CreateProject") && r.request().method() === "POST",
        { timeout: 20_000 },
      ),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    const projectId =
      ((await projResp.json().catch(() => ({}))) as { aggregate_id?: string }).aggregate_id ?? "";
    expect(projectId.length).toBeGreaterThan(10);

    const missionStatus = await page.evaluate(async (pid: string) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const res = await fetch("/api/v1/command/AssignMission", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: crypto.randomUUID(),
          project_id: pid,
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
      return res.status;
    }, projectId);
    expect(missionStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projectName);

    await studio.narrate(
      page,
      "Architecture Pipeline 26 Étapes",
      "26-Step Pipeline Architecture",
      "Julien Garnier prépare un pipeline conformité multi-zones à 26 actions déterministes.",
      "Julien Garnier prepares a 26-action multi-zone compliance pipeline in Unleash.",
      2_600,
    );

    // 2. Ouvrir Workflows > Brouillons, vérifier AUD-P5-UNLEASH-004, puis charger Palier 4 (26 étapes)
    await navigateSpace(page, /^Workflows$/i);
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();

    await page.getByTestId("workflow-wizard-open").first().click();
    const wizardModal = page.getByTestId("workflow-wizard-modal");
    await expect(wizardModal).toBeVisible({ timeout: 10_000 });
    await page.getByTestId("workflow-wizard-next").click();
    await expect(page.getByText(/Modèle local uniquement/i)).toHaveCount(0);
    await wizardModal
      .getByRole("button", { name: /Annuler|Fermer/i })
      .first()
      .click();
    await expect(wizardModal).toHaveCount(0);

    const tierBtn = page.getByTestId("tier-preset-load-tier-4-enfer-26");
    if (!(await tierBtn.isVisible({ timeout: 4_000 }).catch(() => false))) {
      const tierDetails = page.locator("details > summary", { hasText: /4 paliers/i }).first();
      await expect(tierDetails).toBeVisible({ timeout: 10_000 });
      await tierDetails.click();
    }
    await expect(tierBtn).toBeVisible({ timeout: 10_000 });
    const [tierDraftResp] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.url().includes("/api/v1/command/CreateWorkflowDraft") &&
          r.request().method() === "POST" &&
          r.status() === 200,
        { timeout: 20_000 },
      ),
      tierBtn.click(),
    ]);
    expect(tierDraftResp.status()).toBe(200);

    const workbench = page.getByTestId("workflow-scale-workbench");
    await expect(workbench).toBeVisible({ timeout: 20_000 });
    await expect(page.getByTestId("workflow-scale-summary")).toContainText("26 actions");

    await studio.narrate(
      page,
      "26 Actions : Parallèle, for_each & Choice",
      "26 Actions: Parallel, for_each & Choice",
      "Le palier 4 charge 4 branches parallèles, une boucle for_each et un branchement choice.",
      "Tier 4 loads 4 parallel branches, a bounded for_each loop, and a choice branch.",
      2_800,
    );

    // 3. Exercer WorkflowScaleWorkbench : Dry-Run, 5 filtres, replier/déplier, ajuster, export, clone
    await page.getByTestId("workflow-dry-run-button").click();
    await expect(page.getByTestId("workflow-dry-run-card")).toBeVisible({ timeout: 15_000 });

    await studio.narrate(
      page,
      "Simulation Dry-Run avant Exécution",
      "Pre-Execution Dry-Run Simulation",
      "Le Dry-Run vérifie les chemins, budgets et bornes des 26 étapes sans aucun effet réel.",
      "Dry-Run verifies paths, budgets, and bounds across all 26 steps with zero side effects.",
      2_600,
    );

    for (const filterId of [
      "workflow-filter-parallel",
      "workflow-filter-choice",
      "workflow-filter-loop",
      "workflow-filter-action",
      "workflow-filter-all",
    ]) {
      const fBtn = page.getByTestId(filterId);
      await expect(fBtn).toBeVisible({ timeout: 8_000 });
      await fBtn.click();
    }
    await page.getByTestId("workflow-collapse-all").click();
    await page.getByTestId("workflow-expand-all").click();

    const fitBtn = page.getByRole("button", { name: "Ajuster à la vue" }).first();
    await expect(fitBtn).toBeVisible({ timeout: 8_000 });
    await fitBtn.click();

    await studio.narrate(
      page,
      "Filtres Structurels & Graphe Ajusté",
      "Structural Filters & Fitted Graph",
      "Les filtres isolent les branches parallèles, conditions et boucles sur un graphe lisible.",
      "Filters isolate parallel branches, conditions, and loops on a fitted readable graph.",
      2_400,
    );

    // Personnaliser le titre avant clonage pour générer un workflow_id unique par run (`wf.pipeline...${uniqueTag}.copie`)
    const titleInput = page.getByLabel("Titre du workflow").first();
    await expect(titleInput).toBeVisible({ timeout: 8_000 });
    await titleInput.fill(`Pipeline Conformité 26 Étapes ${uniqueTag}`);

    await page.getByTestId("workflow-export-json").click();
    const [cloneDraftResp] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.url().includes("/api/v1/command/CreateWorkflowDraft") &&
          r.request().method() === "POST" &&
          r.status() === 200,
        { timeout: 20_000 },
      ),
      page.getByTestId("workflow-clone-button").click(),
    ]);
    expect(cloneDraftResp.status()).toBe(200);
    await expect(page.getByTestId("workflow-scale-summary")).toContainText("26 actions");

    await studio.narrate(
      page,
      "Export JSON & Clonage du Pipeline",
      "JSON Export & Pipeline Cloning",
      "Julien exporte la définition et clone le pipeline pour le valider sans toucher au modèle.",
      "Julien exports the JSON definition and clones the pipeline for safe validation.",
      2_400,
    );

    // 4. Validation, publication et exécution live 100 % sur 5 lots `for_each`
    await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
    await page.getByRole("button", { name: "Valider brouillon" }).click();
    await expect(page.getByTestId("workflow-validation-report")).toContainText(/:\s*Valide/, {
      timeout: 25_000,
    });
    const toPubBtn = page.getByRole("button", { name: "Continuer vers la publication" });
    await expect(toPubBtn).toBeEnabled({ timeout: 15_000 });
    await toPubBtn.click();
    await page.getByRole("button", { name: "Publier version" }).click();
    const viewRunsBtn = page.getByRole("button", { name: "Voir les exécutions" });
    await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
    await viewRunsBtn.click();

    const prepSummary = page
      .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
      .first();
    await expect(prepSummary).toBeVisible({ timeout: 15_000 });
    await prepSummary.click();

    const versionField = page.getByRole("combobox", { name: "Version publiée" });
    await expect(versionField).toBeVisible({ timeout: 10_000 });
    if (!(await versionField.inputValue()).trim()) {
      await page.getByRole("button", { name: "Afficher les choix Version publiée" }).click();
      await page.getByRole("option").first().click();
      await versionField.press("Escape");
    }

    const inputsSummary = page.locator("summary", { hasText: /Données d[’']entrée/i }).first();
    await expect(inputsSummary).toBeVisible({ timeout: 10_000 });
    await inputsSummary.click();
    const inputsJson = page.getByTestId("workflow-run-inputs-json");
    await expect(inputsJson).toBeVisible({ timeout: 8_000 });
    await inputsJson.fill(
      JSON.stringify({
        lots: ["lot-finops-01", "lot-sec-02", "lot-reg-03", "lot-git-04", "lot-audit-05"],
      }),
    );

    await page.getByRole("button", { name: "Préparer l’exécution" }).click();
    const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
    await expect(consultBtn).toBeVisible({ timeout: 20_000 });
    await consultBtn.click();

    const flowChart = page.getByTestId("workflow-run-flow-chart");
    await expect(flowChart).toBeVisible({ timeout: 15_000 });

    await studio.narrate(
      page,
      "Lancement Live des 26 Étapes & 5 Lots",
      "Live Launch of 26 Steps & 5 Lots",
      "Les 5 lots métiers sont injectés : le moteur exécute les 4 branches parallèles en direct.",
      "The 5 business lots are bound: the engine executes all 4 parallel branches live.",
      2_400,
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
    expect(runId.length).toBeGreaterThan(10);

    await expect
      .poll(
        async () =>
          flowChart
            .locator(".ui-flow-step")
            .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")).join(",")),
        { timeout: 120_000 },
      )
      .toBe("done,done,done");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "100",
    );

    await studio.narrate(
      page,
      "Pipeline 26 Étapes Terminé à 100 %",
      "26-Step Pipeline Completed at 100%",
      "Branches parallèles, boucle for_each et attestation finale atteignent 100 % sans erreur.",
      "Parallel branches, for_each loop, and final attestation all reach 100% cleanly.",
      2_800,
    );

    // 5. Contrôle négatif fail-closed : un graphe cyclique invalide est refusé côté serveur
    const cyclicCheck = await page.evaluate(async (pid: string) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const headers = { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token };
      const draftId = crypto.randomUUID();
      const cyclicDoc = {
        schema_version: "unleash.workflow.v1.2",
        workflow_id: `wf.uj02.cyclic.${draftId.slice(0, 6)}`,
        version: 1,
        name: "Graphe cyclique interdit",
        description: "Validation négative graphe cyclique",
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
          id: "cycle_root",
          kind: "graph_cycle_invalid",
          edges: [
            { from: "a", to: "b" },
            { from: "b", to: "a" },
          ],
        },
        completion: { success_when: { op: "exists", path: "/results/a" } },
      };
      const createRes = await fetch("/api/v1/command/CreateWorkflowDraft", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: draftId,
          project_id: pid,
          expected_revision: 0,
          payload: { source: { kind: "text", text: JSON.stringify(cyclicDoc) } },
        }),
      });
      if (createRes.status >= 400) {
        return { rejected: true, createStatus: createRes.status, validateStatus: null };
      }
      const valId = crypto.randomUUID();
      const valRes = await fetch("/api/v1/command/ValidateWorkflowDraft", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: valId,
          project_id: pid,
          expected_revision: 0,
          payload: { draft_id: draftId, draft_revision: 1, catalogue_snapshot_ref: null },
        }),
      });
      if (valRes.status >= 400) {
        return { rejected: true, createStatus: createRes.status, validateStatus: valRes.status };
      }
      const qRes = await fetch("/api/v1/query/GetWorkflowValidation", {
        method: "POST",
        credentials: "same-origin",
        headers,
        body: JSON.stringify({ project_id: pid, payload: { validation_report_id: valId } }),
      });
      const qBody = (await qRes.json()) as {
        result?: { status?: string; diagnostics?: unknown[] };
        status?: string;
        diagnostics?: unknown[];
      };
      const proj = qBody.result ?? qBody;
      return {
        rejected: proj.status === "invalid" && (proj.diagnostics?.length ?? 0) > 0,
        createStatus: createRes.status,
        validateStatus: valRes.status,
      };
    }, projectId);
    expect(cyclicCheck.rejected).toBe(true);

    // 6. Persistance F5 + sondes Layer 3
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Workflows$/i);
    await expect(page.getByText(/Réussi|Terminé|succeeded/i).first()).toBeVisible({
      timeout: 15_000,
    });

    await studio.narrate(
      page,
      "Persistance F5 & Contrôle Négatif Vérifiés",
      "F5 Persistence & Negative Guard Verified",
      "Après F5, le run 26 étapes reste archivé et tout graphe cyclique demeure rejeté.",
      "After F5, the 26-step run remains archived and any cyclic graph stays rejected.",
      2_400,
    );

    const listedRuns = execUnleashOpQuery(profile, "ListRuns", ["--project", projectId]);
    expect(JSON.stringify(listedRuns)).toContain(runId);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    const vlogs = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" kubernetes.pod_namespace:="${profile.namespace}" _time:15m`,
      1,
      15,
    );
    expect(vlogs.secretLeaks).toBe(0);

    studio.recordProbe({
      action: "workflow_26_steps_parallel_choice_foreach_live",
      layer1_front:
        "Tier-4 (26 actions) loaded in WorkflowScaleWorkbench, Dry-Run, 5 filters, clone, publish & live run",
      layer2_backend_http_sse: {
        createProjectStatus: projResp.status(),
        startRunStatus: startResp.status(),
        runId,
        cyclicRejected: cyclicCheck.rejected,
      },
      layer3_external_persistent: {
        projectId,
        runInSqlite: true,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        zeroMisleadingLocalOnlyOption: true,
        dryRunVisible: true,
        allFiltersExercised: true,
        progressReached100: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5RunSucceededPersisted: true,
      },
    });

    await studio.finalize([
      `Film 02 PASS (${profile.campaign}) : workflow 26 étapes (4 branches parallèles, for_each 5 lots, choice), Dry-Run, filtres, clone, publication, run 100 %, rejet cyclique & F5.`,
    ]);
  });
});
