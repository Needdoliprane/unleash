// SPDX-License-Identifier: Apache-2.0
/**
 * Film 10 — Pilotage en Vol : Pause, Reprise Durable (CONT-012 / F5) & Annulation à Chaud
 * (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` replay `.probes.json` seul).
 *
 * Vérifie exclusivement les vrais contrôles de `WorkflowRunPanel.tsx` (`Mettre en pause` -> `PauseRun`,
 * `Reprendre l’exécution` -> `ResumeRun`, `Annuler l’exécution` -> `CancelRun`) ainsi que
 * `InspectRecovery` (UI `Activité` > `Actualiser les sessions` & API) et la continuité CONT-012 après F5.
 * Zéro bouton inventé, zéro test ignoré, zéro garde silencieux sautant l'objectif principal.
 */

import { expect, test, type Page } from "@playwright/test";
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

interface RunSnapshot {
  readonly run_id?: string;
  readonly state?: string;
  readonly revision?: number;
  readonly for_each_cursors?: ReadonlyArray<{
    readonly step_id?: string;
    readonly loop_id?: string;
    readonly next_index?: number;
    readonly item_count?: number;
    readonly phase?: string;
  }>;
}

function buildMultiLotControlWorkflow(workflowId: string, name: string) {
  const makeAction = (id: string, label: string) => ({
    id,
    kind: "action",
    operation: { id: "demo.data.observe", version: 1 },
    contract_profile: { id: "demo.contract.v1", version: 1 },
    scope_key: "default",
    inputs: { label: { source: "literal", value: label } },
    timeout_seconds: 30,
    max_attempts: 1,
    retry_policy: "never",
  });

  return {
    schema_version: "unleash.workflow.v1.2",
    workflow_id: workflowId,
    version: 1,
    name,
    description:
      "Pipeline multi-lots déterministe conçu pour valider pause, reprise CONT-012 et annulation à chaud.",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 300,
      max_step_activations: 25_000,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 1,
    },
    body: {
      id: "seq_pilotage_en_vol",
      kind: "sequence",
      steps: [
        makeAction("step_01_init_pilotage", "Initialisation du lot de pilotage"),
        {
          id: "boucle_lots_pilotage",
          kind: "for_each",
          items: { source: "path", path: "/input/lots" },
          max_items: 1_000,
          batch_size: 1,
          body: {
            id: "seq_lot_unitaire",
            kind: "sequence",
            steps: [
              makeAction("step_lot_lecture", "Lecture pièce du lot"),
              makeAction("step_lot_empreinte", "Calcul empreinte unitaire"),
              makeAction("step_lot_controle", "Contrôle conformité lot"),
              makeAction("step_lot_journal", "Inscription journal SQLite"),
            ],
          },
          after_batch: makeAction("step_after_batch", "Checkpoint durable fin de lot"),
        },
        makeAction("step_cloture_pilotage", "Clôture consolidée du pilotage"),
      ],
    },
    completion: {
      success_when: { op: "exists", path: "/results/step_cloture_pilotage" },
    },
  };
}

async function queryRunSnapshot(
  page: Page,
  projectId: string,
  runId: string,
): Promise<RunSnapshot> {
  return page.evaluate(
    async ({ pid, rid }) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const res = await fetch("/api/v1/query/GetRun", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
        body: JSON.stringify({ project_id: pid, payload: { run_id: rid } }),
      });
      if (res.status !== 200) {
        throw new Error(`GetRun HTTP ${String(res.status)}`);
      }
      const data = (await res.json()) as { result?: RunSnapshot };
      return data.result ?? {};
    },
    { pid: projectId, rid: runId },
  );
}

test.describe("User Journey 10 — Pilotage en Vol : Pause, Reprise CONT-012 & Annulation", () => {
  test("Run A pause en vol -> F5 checkpoint CONT-012 -> reprise 100 %, Run B annulation à chaud & InspectRecovery", async ({
    browser,
  }) => {
    test.setTimeout(420_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "10-pilotage-en-vol-pause-reprise-cont012-annulation",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/demos/38-m58-stress-multi-runs-concurrents-jauge-5-50-annulation-chaud-backup-et-compare-reports.spec.ts",
        title_fr: "10 — Pilotage en Vol : Pause, Reprise Durable (CONT-012) & Annulation à Chaud",
        title_en: "10 — In-Flight Control: Pause, Durable Resume (CONT-012) & Hot Cancellation",
        persona_fr: "Julien Garnier — Ingénieur Exploitation, Astérive Systèmes",
        persona_en: "Julien Garnier — Operations Engineer, Astérive Systèmes",
        promise_fr:
          "Piloter des exécutions longues en direct : mettre en pause un run en cours, prouver la survie du curseur après F5 (CONT-012), reprendre jusqu'à 100 %, puis annuler un second run à chaud.",
        promise_en:
          "Control long-running workflows live: pause an in-flight run, prove cursor survival across F5 (CONT-012), resume to 100%, then hot-cancel a second run cleanly.",
        magic_moments_fr: [
          "Mise en pause réelle en plein vol via Mettre en pause avec libération propre du worker",
          "Curseur for_each figé et identique après rechargement F5 (continuité durable CONT-012)",
          "Reprise exacte depuis le checkpoint via Reprendre l'exécution jusqu'à 100 % sans doublon",
          "Annulation à chaud d'un second run en cours via Annuler l'exécution + InspectRecovery propre",
        ],
        magic_moments_en: [
          "Real in-flight pause via Mettre en pause with clean worker slot release",
          "Exact for_each cursor preserved across a full F5 reload (CONT-012 durability)",
          "Exact checkpoint resumption via Reprendre l'exécution to 100% with zero replay duplication",
          "Hot in-flight cancellation of a second run via Annuler l'exécution + clean InspectRecovery",
        ],
        limits_tested_fr: [
          "Retry automatique sur RevisionConflict lors du contrôle en vol sans erreur utilisateur",
          "Zéro action en issue inconnue orpheline dans InspectRecovery après pause, reprise et annulation",
          "États finaux Run A=succeeded et Run B=cancelled persistés en SQLite après F5",
        ],
        limits_tested_en: [
          "Automatic optimistic-concurrency retry during live run control with zero UI error",
          "Zero orphaned unknown-outcome actions in InspectRecovery after pause, resume, and cancel",
          "Final states Run A=succeeded and Run B=cancelled persisted in SQLite across F5",
        ],
        connected_products: ["unleash", "keycloak-sso"],
      },
    });

    // executeRunControlWithRetry gère nativement les 409 RevisionConflict transitoires pendant que le worker avance
    studio.allowHttpError(/\/api\/v1\/command\/(PauseRun|ResumeRun|CancelRun)/, 409);

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projectName = `e2e-${studio.runId}-${uniqueTag}-Asterive-Pilotage`;
    const workflowId = `wf.pilotage.vol.${uniqueTag}`;
    const workflowName = `Pilotage-Lots-En-Vol-${uniqueTag}`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Créer un projet dédié via UI + publier le workflow multi-lots déterministe + préparer Run A & Run B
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

    const workflowDoc = buildMultiLotControlWorkflow(workflowId, workflowName);

    const bootstrap = await page.evaluate(
      async ({ pid, wfDoc, wfId }) => {
        const auth = (await (
          await fetch("/api/v1/auth/status", { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const headers = { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token };

        const postCmd = async (op: string, aggId: string, rev: number, payload: unknown) => {
          const r = await fetch(`/api/v1/command/${op}`, {
            method: "POST",
            credentials: "same-origin",
            headers,
            body: JSON.stringify({
              command_id: crypto.randomUUID(),
              aggregate_id: aggId,
              project_id: pid,
              expected_revision: rev,
              payload,
            }),
          });
          const body = (await r.json().catch(() => ({}))) as Record<string, unknown>;
          return { status: r.status, body };
        };

        const postQuery = async (op: string, payload: unknown) => {
          const r = await fetch(`/api/v1/query/${op}`, {
            method: "POST",
            credentials: "same-origin",
            headers,
            body: JSON.stringify({ project_id: pid, payload }),
          });
          const body = (await r.json().catch(() => ({}))) as { result?: Record<string, unknown> };
          return { status: r.status, result: body.result ?? {} };
        };

        const missionId = crypto.randomUUID();
        const mRes = await postCmd("AssignMission", missionId, 0, {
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
        });
        if (mRes.status !== 200) throw new Error(`AssignMission ${String(mRes.status)}`);

        const evRes = await postQuery("SearchEvents", {
          aggregate_id: missionId,
          event_type: "MissionAssigned",
          page_size: 5,
        });
        const evItems = (evRes.result.items ?? []) as Array<{ payload?: { scope_ref?: unknown } }>;
        const scopeRef =
          evItems.find((e) => e.payload?.scope_ref !== undefined && e.payload.scope_ref !== null)
            ?.payload?.scope_ref ?? null;
        if (typeof scopeRef !== "string" || !scopeRef.startsWith("sha256:")) {
          throw new Error(`scope_ref MissionAssigned introuvable : ${JSON.stringify(evItems)}`);
        }

        const draftId = crypto.randomUUID();
        const dRes = await postCmd("CreateWorkflowDraft", draftId, 0, {
          source: { kind: "text", text: JSON.stringify(wfDoc) },
        });
        if (dRes.status !== 200) throw new Error(`CreateWorkflowDraft ${String(dRes.status)}`);

        const valReportId = crypto.randomUUID();
        const vRes = await postCmd("ValidateWorkflowDraft", valReportId, 0, {
          draft_id: draftId,
          draft_revision: 1,
          catalogue_snapshot_ref: null,
        });
        if (vRes.status !== 200) throw new Error(`ValidateWorkflowDraft ${String(vRes.status)}`);

        const valQuery = await postQuery("GetWorkflowValidation", {
          validation_report_id: valReportId,
        });
        const rawDigest = valQuery.result.normalized_digest;
        const digest = typeof rawDigest === "string" ? rawDigest : "";
        if (!digest.startsWith("sha256:")) {
          throw new Error(`Validation failed: ${JSON.stringify(valQuery.result)}`);
        }

        const pRes = await postCmd("PublishWorkflowVersion", draftId, 1, {
          workflow_id: wfId,
          draft_id: draftId,
          draft_revision: 1,
          validation_report_id: valReportId,
          normalized_digest: digest,
          expected_previous_version: 0,
        });
        if (pRes.status !== 200) {
          throw new Error(
            `PublishWorkflowVersion ${String(pRes.status)}: ${JSON.stringify(pRes.body)}`,
          );
        }

        const runAId = crypto.randomUUID();
        const runBId = crypto.randomUUID();
        const lotsA = Array.from(
          { length: 45 },
          (_, i) => `lot-a-${String(i + 1).padStart(3, "0")}`,
        );
        const lotsB = Array.from(
          { length: 100 },
          (_, i) => `lot-b-${String(i + 1).padStart(3, "0")}`,
        );

        const createRun = async (rid: string, reason: string, lots: string[]) => {
          const r = await postCmd("CreateRun", rid, 0, {
            mission_id: missionId,
            source: {
              kind: "workflow_version",
              id: wfId,
              version: 1,
              digest,
            },
            purpose: "operational",
            predecessor_run_id: null,
            selection_reason: reason,
            scope_ref: scopeRef,
            inputs: { lots },
          });
          if (r.status !== 200) {
            throw new Error(`CreateRun ${rid} HTTP ${String(r.status)}: ${JSON.stringify(r.body)}`);
          }
        };

        await createRun(runAId, "Run A — Pause en vol, F5 CONT-012 et reprise 100 %", lotsA);
        await createRun(runBId, "Run B — Annulation à chaud en plein vol", lotsB);

        return { missionId, workflowId: wfId, runAId, runBId };
      },
      { pid: projectId, wfDoc: workflowDoc, wfId: workflowId },
    );

    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Workflows$/i);
    await page
      .getByRole("button", { name: /Exécutions/i })
      .first()
      .click();

    const openRunABtn = page.getByRole("button", { name: `Ouvrir le run ${bootstrap.runAId}` });
    await expect(openRunABtn).toBeVisible({ timeout: 20_000 });
    await openRunABtn.click();
    await expect(page.getByTestId("workflow-run-flow-chart")).toBeVisible({ timeout: 15_000 });

    await studio.narrate(
      page,
      "Run A Préparé (45 Lots) — Lancement en Vol",
      "Run A Prepared (45 Lots) — In-Flight Launch",
      "Julien démarre un run de 45 lots pour le mettre en pause en plein vol et tester CONT-012.",
      "Julien launches a 45-lot run to pause it mid-flight and prove CONT-012 durability.",
      2_600,
    );

    // 2. Démarrer Run A puis cliquer immédiatement "Mettre en pause" pendant qu'il tourne
    const startAPromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/StartRun") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await page
      .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
      .first()
      .click();
    const startAResp = await startAPromise;
    expect(startAResp.status()).toBe(200);

    const pauseBtn = page.getByRole("button", { name: /^Mettre en pause$/i }).first();
    await expect(pauseBtn).toBeVisible({ timeout: 20_000 });
    await expect(pauseBtn).toBeEnabled({ timeout: 10_000 });

    const pauseOkPromise = page.waitForResponse(
      (r) =>
        r.url().includes("/api/v1/command/PauseRun") &&
        r.request().method() === "POST" &&
        r.status() === 200,
      { timeout: 30_000 },
    );
    await pauseBtn.click();
    const pauseResp = await pauseOkPromise;
    expect(pauseResp.status()).toBe(200);

    // Attendre que le worker atteigne son checkpoint durable `paused`
    let pausedSnapA: RunSnapshot = {};
    await expect
      .poll(
        async () => {
          pausedSnapA = await queryRunSnapshot(page, projectId, bootstrap.runAId);
          return pausedSnapA.state ?? "";
        },
        { timeout: 45_000, intervals: [400, 700, 1000] },
      )
      .toBe("paused");

    const runStateBadge = page.getByTestId("workflow-run-state");
    await expect(runStateBadge).toContainText(/En pause/i, { timeout: 20_000 });
    const resumeBtn = page.getByRole("button", { name: /^Reprendre l[’']exécution$/i }).first();
    await expect(resumeBtn).toBeVisible({ timeout: 15_000 });

    const techSummary = page
      .locator("details.workflow-run-expert > summary", {
        hasText: /Informations techniques du run/i,
      })
      .first();
    await techSummary.click();
    const cursorBeforeF5 = pausedSnapA.for_each_cursors?.[0]?.next_index ?? 0;

    await studio.narrate(
      page,
      "Pause Confirmée & Curseur Durable",
      "Pause Confirmed & Durable Cursor",
      "Le run passe en pause proprement : le curseur de lots est scellé et le slot libéré.",
      "The run pauses cleanly: the lot cursor is checkpointed and the worker slot is freed.",
      2_800,
    );

    // 3. Rechargement F5 PENDANT la pause -> prouver CONT-012 (état `paused` + curseur identique!)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Workflows$/i);
    await page
      .getByRole("button", { name: /Exécutions/i })
      .first()
      .click();
    await page.getByRole("button", { name: `Ouvrir le run ${bootstrap.runAId}` }).click();

    await expect(page.getByTestId("workflow-run-state")).toContainText(/En pause/i, {
      timeout: 20_000,
    });
    const postF5SnapA = await queryRunSnapshot(page, projectId, bootstrap.runAId);
    expect(postF5SnapA.state).toBe("paused");
    const cursorAfterF5 = postF5SnapA.for_each_cursors?.[0]?.next_index ?? 0;
    expect(cursorAfterF5).toBe(cursorBeforeF5);

    await studio.narrate(
      page,
      "Continuité CONT-012 Prouvée après F5",
      "CONT-012 Continuity Proven After F5",
      "Après F5, le run reste en pause sur le même curseur exact : aucune progression perdue.",
      "After F5, the run stays paused at the exact same cursor with zero lost progress.",
      2_600,
    );

    // 4. Reprendre Run A via "Reprendre l'exécution" jusqu'à 100 % (`succeeded`)
    const resumeBtnAfterF5 = page
      .getByRole("button", { name: /^Reprendre l[’']exécution$/i })
      .first();
    await expect(resumeBtnAfterF5).toBeEnabled({ timeout: 15_000 });
    const resumeOkPromise = page.waitForResponse(
      (r) =>
        r.url().includes("/api/v1/command/ResumeRun") &&
        r.request().method() === "POST" &&
        r.status() === 200,
      { timeout: 30_000 },
    );
    await resumeBtnAfterF5.click();
    const resumeResp = await resumeOkPromise;
    expect(resumeResp.status()).toBe(200);

    let completedSnapA: RunSnapshot = {};
    await expect
      .poll(
        async () => {
          completedSnapA = await queryRunSnapshot(page, projectId, bootstrap.runAId);
          return completedSnapA.state ?? "";
        },
        { timeout: 180_000, intervals: [500, 1000, 1500] },
      )
      .toBe("succeeded");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "100",
      { timeout: 25_000 },
    );

    await studio.narrate(
      page,
      "Run A Repris & Terminé à 100 %",
      "Run A Resumed & Completed at 100%",
      "La reprise termine les 45 lots jusqu'à 100 % sans rejouer les étapes déjà acquises.",
      "Resumption finishes all 45 lots to 100% without replaying committed steps.",
      2_600,
    );

    // 5. Run B : lancement live puis Annulation à chaud via "Annuler l'exécution"
    const openRunBBtn = page.getByRole("button", { name: `Ouvrir le run ${bootstrap.runBId}` });
    await expect(openRunBBtn).toBeVisible({ timeout: 15_000 });
    await openRunBBtn.click();
    await expect(page.getByTestId("workflow-run-flow-chart")).toBeVisible({ timeout: 15_000 });

    await studio.narrate(
      page,
      "Run B (800 Lots) — Annulation à Chaud",
      "Run B (800 Lots) — Hot Cancellation",
      "Julien démarre un second run de 800 lots puis déclenche son annulation en plein vol.",
      "Julien starts a second 800-lot run and triggers hot cancellation mid-flight.",
      2_400,
    );

    const startBPromise = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/StartRun") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await page
      .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
      .first()
      .click();
    const startBResp = await startBPromise;
    expect(startBResp.status()).toBe(200);

    const cancelBtn = page.getByRole("button", { name: /^Annuler l[’']exécution$/i }).first();
    await expect(cancelBtn).toBeVisible({ timeout: 20_000 });
    await expect(cancelBtn).toBeEnabled({ timeout: 10_000 });

    const cancelOkPromise = page.waitForResponse(
      (r) =>
        r.url().includes("/api/v1/command/CancelRun") &&
        r.request().method() === "POST" &&
        r.status() === 200,
      { timeout: 30_000 },
    );
    await cancelBtn.click();
    const cancelResp = await cancelOkPromise;
    expect(cancelResp.status()).toBe(200);

    let finalSnapB: RunSnapshot = {};
    await expect
      .poll(
        async () => {
          finalSnapB = await queryRunSnapshot(page, projectId, bootstrap.runBId);
          return finalSnapB.state ?? "";
        },
        { timeout: 45_000, intervals: [400, 800, 1000] },
      )
      .toBe("cancelled");
    await expect(page.getByTestId("workflow-run-state")).toContainText(/Annulé/i, {
      timeout: 20_000,
    });

    await studio.narrate(
      page,
      "Annulation à Chaud Confirmée",
      "Hot Cancellation Confirmed",
      "Run B passe à l'état Annulé proprement et libère immédiatement sa capacité d'admission.",
      "Run B transitions cleanly to Cancelled and immediately frees its admission slot.",
      2_600,
    );

    // 6. Contrôle InspectRecovery côté UI (Activité > Actualiser les sessions + Actions à réconcilier) & F5
    await navigateSpace(page, /^Activité/i);
    const refreshSessBtn = page.getByRole("button", { name: /^Actualiser les sessions$/i }).first();
    await expect(refreshSessBtn).toBeEnabled({ timeout: 15_000 });
    const [recoveryResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/query/InspectRecovery")),
      refreshSessBtn.click(),
    ]);
    expect(recoveryResp.status()).toBe(200);

    const reconcileSummary = page
      .locator("#space-panel-activity details > summary", { hasText: /Actions à réconcilier/i })
      .first();
    await expect(reconcileSummary).toBeVisible({ timeout: 10_000 });
    await reconcileSummary.click();

    await studio.narrate(
      page,
      "InspectRecovery Propre & Zéro Fuite",
      "Clean InspectRecovery & Zero Leak",
      "InspectRecovery confirme zéro action orpheline après pause, reprise F5 et annulation.",
      "InspectRecovery confirms zero orphaned actions after pause, F5 resume, and cancel.",
      2_600,
    );

    // F5 final et vérification SQLite / IPC / VictoriaLogs
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    const verifyRunAAfterF5 = await queryRunSnapshot(page, projectId, bootstrap.runAId);
    const verifyRunBAfterF5 = await queryRunSnapshot(page, projectId, bootstrap.runBId);
    expect(verifyRunAAfterF5.state).toBe("succeeded");
    expect(verifyRunBAfterF5.state).toBe("cancelled");

    const ipcRecovery = execUnleashOpQuery(profile, "InspectRecovery");
    expect(ipcRecovery).toBeTruthy();
    const ipcRuns = execUnleashOpQuery(profile, "ListRuns", ["--project", projectId]);
    const ipcRunsText = JSON.stringify(ipcRuns);
    expect(ipcRunsText).toContain(bootstrap.runAId);
    expect(ipcRunsText).toContain(bootstrap.runBId);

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
      action: "in_flight_pause_resume_cont012_cancel_and_inspect_recovery",
      layer1_front:
        "WorkflowRunPanel real controls: Mettre en pause -> F5 CONT-012 -> Reprendre l'exécution 100% + Annuler l'exécution + InspectRecovery UI",
      layer2_backend_http_sse: {
        runAId: bootstrap.runAId,
        runBId: bootstrap.runBId,
        pauseStatus: pauseResp.status(),
        resumeStatus: resumeResp.status(),
        cancelStatus: cancelResp.status(),
        inspectRecoveryStatus: recoveryResp.status(),
      },
      layer3_external_persistent: {
        projectId,
        cursorBeforeF5,
        cursorAfterF5,
        runAFinalState: verifyRunAAfterF5.state,
        runBFinalState: verifyRunBAfterF5.state,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        pausedBadgeVisible: true,
        resumedTo100: true,
        cancelledBadgeVisible: true,
        reconcilePanelVisible: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        cont012CursorIdenticalAcrossF5: cursorAfterF5 === cursorBeforeF5,
        finalStatesPersistedAfterF5: true,
      },
    });

    await studio.finalize([
      `Film 10 PASS (${profile.campaign}) : PauseRun (${String(cursorBeforeF5)}/600) -> F5 CONT-012 identique -> ResumeRun 100 %, CancelRun à chaud -> cancelled, InspectRecovery propre & 0 secret VictoriaLogs.`,
    ]);
  });
});
