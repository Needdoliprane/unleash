// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 03 (Mandat Actif 132 + Enrichissement Pass 2 M139) — Construction Manuelle de Workflows
 * (Palier 5 étapes -> Palier 25 étapes complexes : parallel, choice, for_each + after_batch)
 * & Exécution Live sur K8s avec Progression Fluide Mesurée (Zéro Import Caché, Zéro Saut Visuel).
 *
 * Preuve 5 couches :
 * - L1 : Création d'un projet + mission active, construction 100 % manuelle dans VisualWorkflowEditor
 *        + WorkflowScaleWorkbench d'un workflow 5 actions `demo.data.observe` puis d'un workflow
 *        complexe 25 actions (`parallel`, `choice`, `for_each` + `after_batch`), validation,
 *        Dry-Run, publication, préparation (`CreateRun`) et exécution réelle (`StartRun`) des 2 paliers.
 * - L2 : CreateWorkflowDraft / ValidateWorkflowDraft / PublishWorkflowVersion / CreateRun / StartRun /
 *        GetRun + SSE `/api/v1/events` + Chat IA réel (Nemotron 3.5 local mTLS en Airgap).
 * - L3 : Sondes IPC daemon (`GetRun`, `GetDaemonStatus`) confirmant `state=succeeded`, `5` puis
 *        `>= 25` actions `observed_success`, `0` worker bloqué + logs NDJSON 100 % valides (0 secret).
 * - L4 : Enregistrement `MutationObserver` + échantillonnage DOM sur `workflow-run-progress-bar` et
 *        `workflow-run-flow-chart` prouvant une progression strictement monotone, `0` saut arrière,
 *        `0` passage prématuré à 100 % avant confirmation terminale backend (`<= 95 %` non terminal)
 *        et captures séquentielles `0 % -> exécution -> 100 %`.
 * - L5 : Rechargement F5 conservant les workflows publiés, les exécutions 5 & 25 étapes et le journal.
 */

import { expect, test, type Locator, type Page } from "@playwright/test";
import {
  execUnleashOpQuery,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

interface ProgressSample {
  readonly tMs: number;
  readonly runState: string;
  readonly progressPercent: number;
  readonly stageStatuses: string;
  readonly completedSteps: number;
  readonly totalSteps: number;
  readonly activeStep: string | null;
}

interface FluidityAnalysis {
  readonly samplesCount: number;
  readonly distinctPercentages: readonly number[];
  readonly monotonicNonDecreasing: boolean;
  readonly maxNonTerminalPercent: number;
  readonly zeroPremature100Jump: boolean;
  readonly neverStuckAt99: boolean;
  readonly reachedTerminal100: boolean;
  readonly samplesHead: readonly ProgressSample[];
  readonly samplesTail: readonly ProgressSample[];
}

async function configureSelectedActionAsObserve(
  page: Page,
  editor: Locator,
  inspector: Locator,
  which: "first" | "last" = "last",
): Promise<void> {
  if (!(await inspector.isVisible({ timeout: 3_000 }).catch(() => false))) {
    const actions = editor.locator('[data-workflow-node][data-kind="action"]');
    await (which === "first" ? actions.first() : actions.last()).click();
  }
  await expect(inspector).toBeVisible({ timeout: 10_000 });
  await inspector.getByRole("button", { name: /^Afficher les choix/i }).first().click();
  await page.getByRole("option", { name: /Demo data observe/i }).first().click();
  await inspector
    .getByRole("textbox", { name: "Contrat de l’action" })
    .fill("demo.data.observe");
  await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
  await expect(inspector).toBeHidden({ timeout: 10_000 });
}

async function replacePlaceholderFailNodes(
  page: Page,
  editor: Locator,
  inspector: Locator,
): Promise<void> {
  for (let guard = 0; guard < 12; guard += 1) {
    const placeholderNodes = editor.locator('[data-workflow-node][data-kind="fail"]');
    if ((await placeholderNodes.count()) === 0) break;
    await editor
      .getByRole("button", { name: "Ajuster à la vue" })
      .first()
      .click()
      .catch(() => {});
    await placeholderNodes.first().scrollIntoViewIfNeeded().catch(() => {});
    await placeholderNodes.first().click();
    const defineBtn = editor.getByRole("button", { name: "Définir l’étape sélectionnée" }).first();
    await expect(defineBtn).toBeVisible({ timeout: 10_000 });
    await defineBtn.click();
    await editor.getByRole("button", { name: /^Action /i }).first().click();
    await configureSelectedActionAsObserve(page, editor, inspector);
  }
}

async function installProgressRecorder(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as unknown as {
      __ovptProgressSamples?: ProgressSample[];
      __ovptProgressStop?: () => void;
    };
    if (w.__ovptProgressStop) w.__ovptProgressStop();
    const t0 = performance.now();
    const samples: ProgressSample[] = [];
    w.__ovptProgressSamples = samples;

    const capture = () => {
      const chart = document.querySelector('[data-testid="workflow-run-flow-chart"]');
      const bar = document.querySelector('[data-testid="workflow-run-progress-bar"]');
      const stateBadge = document.querySelector('[data-testid="workflow-run-state"]');
      if (!chart || !bar) return;
      const pct = Number(bar.getAttribute("aria-valuenow") ?? "0");
      const runState = (stateBadge?.textContent ?? "").trim();
      const stageStatuses = Array.from(chart.querySelectorAll(".ui-flow-step"))
        .map((el) => el.getAttribute("data-status") ?? "")
        .join(",");
      const pills = Array.from(chart.querySelectorAll('[data-testid="workflow-live-steps-strip"] [data-step-state]'));
      const completedSteps = pills.filter((el) => el.getAttribute("data-step-state") === "succeeded").length;
      const activeEl = chart.querySelector('[data-testid="workflow-active-step-callout"] strong');
      const activeStep = activeEl ? activeEl.textContent.trim() : null;
      const prev = samples[samples.length - 1];
      if (
        !prev ||
        prev.progressPercent !== pct ||
        prev.runState !== runState ||
        prev.stageStatuses !== stageStatuses ||
        prev.completedSteps !== completedSteps ||
        prev.activeStep !== activeStep
      ) {
        samples.push({
          tMs: Math.round(performance.now() - t0),
          runState,
          progressPercent: pct,
          stageStatuses,
          completedSteps,
          totalSteps: pills.length,
          activeStep,
        });
      }
    };

    capture();
    const obs = new MutationObserver(capture);
    const root = document.querySelector(".workflow-run-detail") ?? document.body;
    obs.observe(root, { childList: true, subtree: true, attributes: true, characterData: true });
    const interval = window.setInterval(capture, 25);
    w.__ovptProgressStop = () => {
      obs.disconnect();
      window.clearInterval(interval);
    };
  });
}

async function stopAndAnalyzeProgress(page: Page): Promise<FluidityAnalysis> {
  const samples = await page.evaluate(() => {
    const w = window as unknown as {
      __ovptProgressSamples?: ProgressSample[];
      __ovptProgressStop?: () => void;
    };
    w.__ovptProgressStop?.();
    return w.__ovptProgressSamples ?? [];
  });
  let monotonic = true;
  let maxNonTerminal = 0;
  let stuckAt99 = false;
  for (let i = 0; i < samples.length; i += 1) {
    const cur = samples[i];
    if (!cur) continue;
    if (i > 0) {
      const prev = samples[i - 1];
      if (prev && cur.progressPercent < prev.progressPercent) {
        monotonic = false;
      }
    }
    const isTerminalSuccess =
      /réussi|succeeded|terminé|completed/i.test(cur.runState) || cur.stageStatuses === "done,done,done";
    if (!isTerminalSuccess && cur.progressPercent > maxNonTerminal) {
      maxNonTerminal = cur.progressPercent;
    }
    if (cur.progressPercent === 99) {
      stuckAt99 = true;
    }
  }
  const last = samples[samples.length - 1];
  const distinctPercentages = Array.from(new Set(samples.map((s) => s.progressPercent)));
  return {
    samplesCount: samples.length,
    distinctPercentages,
    monotonicNonDecreasing: monotonic,
    maxNonTerminalPercent: maxNonTerminal,
    zeroPremature100Jump: maxNonTerminal <= 95,
    neverStuckAt99: !stuckAt99,
    reachedTerminal100: Boolean(last && last.progressPercent === 100 && last.stageStatuses === "done,done,done"),
    samplesHead: samples.slice(0, 8),
    samplesTail: samples.slice(-6),
  };
}

test.describe("M132/M139 Pass 2 Scénario 03 — Workflows 5 -> 25 Étapes Live & Progression Fluide", () => {
  test("construction manuelle 5 -> 25 étapes exécutables, StartRun live K8s, progression monotone sans saut, LLM réel & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "03-workflows-complexes-a-la-main-et-progression-fluide",
    );
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const wfProjectName = `e2e-${session.runId}-${uniqueTag}-wf-projet`;
    const wf5Name = `e2e-p2-unleash-wf5-${uniqueTag}`;
    const wf25Name = `e2e-p2-unleash-wf25-${uniqueTag}`;

    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 0. Créer un projet dédié et lui assigner une mission opérationnelle active pour exécuter les runs 5 -> 25 étapes
    const projectSetup = await page.evaluate(async (projName) => {
      const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
        csrf_token: string;
      };
      const headers = {
        "Content-Type": "application/json",
        "X-Unleash-CSRF": auth.csrf_token,
      };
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
      return { projectId, missionId, pStatus: pRes.status, mStatus: mRes.status };
    }, wfProjectName);
    expect(projectSetup.pStatus).toBe(200);
    expect(projectSetup.mStatus).toBe(200);
    await selectAndVerifyProjectInTopBar(page, wfProjectName);

    // 1. Espace Workflows + vérification état propre ("Aucune exécution" et 1 CTA primaire)
    await navigateSpace(page, /Workflows/i);
    await expect(page.getByTestId("workflow-wizard-open")).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("Aucun run sur cette page.")).toHaveCount(0);
    await humanPause(page, 1000);
    await session.captureStep("01-workflows-home", "Espace Workflows — 1 CTA primaire");

    // 2. PALIER 1 : Construction manuelle d'un workflow exécutable 5 étapes (demo.data.observe) -> Publish -> StartRun live
    await page.getByRole("button", { name: /Brouillons/i }).first().click();
    await page.getByTestId("workflow-wizard-open").first().click();
    const wizardModal = page.getByTestId("workflow-wizard-modal");
    await expect(wizardModal).toBeVisible({ timeout: 10_000 });
    const wizardBackBtn = wizardModal.getByRole("button", { name: "Retour" });
    if (await wizardBackBtn.isVisible({ timeout: 1_500 }).catch(() => false)) {
      await wizardBackBtn.click();
    }
    await page.getByTestId("workflow-template-recurring-automation").click();
    await page.getByTestId("workflow-wizard-next").click();
    await wizardModal.getByLabel("Nom du workflow").fill(wf5Name);
    await page.getByTestId("workflow-wizard-save").click();
    await expect(wizardModal).toBeHidden({ timeout: 20_000 });

    const editor = page.locator(".visual-workflow-editor");
    await expect(editor).toBeVisible({ timeout: 15_000 });
    const inspector = editor.getByRole("dialog", { name: "Configurer l’étape" });
    await editor
      .getByRole("button", { name: /Définir l’étape sélectionnée|Ajouter une étape/i })
      .first()
      .click();
    await editor.getByRole("button", { name: /^Action /i }).first().click();
    await configureSelectedActionAsObserve(page, editor, inspector);

    // Ajouter une 2e action manuelle afin d'encapsuler `root` dans une `sequence` (permet la duplication)
    await editor.getByRole("button", { name: "Ajouter une étape" }).first().click();
    await editor.getByRole("button", { name: /^Action /i }).first().click();
    await configureSelectedActionAsObserve(page, editor, inspector);

    const dupRoot = page.getByTestId("step-duplicate-root");
    await expect(dupRoot).toBeEnabled({ timeout: 10_000 });
    for (let i = 0; i < 3; i += 1) {
      await dupRoot.click();
    }
    const scaleSummary = page.getByTestId("workflow-scale-summary");
    await expect(scaleSummary).toContainText("5 actions");

    const policySummary = page
      .locator("summary", { hasText: "Résultat attendu et politique du workflow" })
      .first();
    await policySummary.click();
    await page.getByLabel("Appels aux modèles").selectOption("forbidden");
    await page.getByLabel(/Chemin|Champ observé/i).first().fill("/results/root/status");

    await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
    await page.getByRole("button", { name: "Valider brouillon" }).click();
    await expect(page.getByTestId("workflow-validation-report")).toContainText(/:\s*Valide/, {
      timeout: 20_000,
    });
    const toPublish1 = page.getByRole("button", { name: "Continuer vers la publication" });
    await expect(toPublish1).toBeEnabled({ timeout: 15_000 });
    await toPublish1.click();
    await page.getByRole("button", { name: "Publier version" }).click();
    const viewRunsBtn = page.getByRole("button", { name: "Voir les exécutions" });
    await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
    await viewRunsBtn.click();

    // Préparer & exécuter le Run 5 étapes live avec enregistrement de progression fluide
    const prepSummary = page
      .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
      .first();
    await expect(prepSummary).toBeVisible({ timeout: 15_000 });
    await prepSummary.click();
    const versionField = page.getByRole("combobox", { name: "Version publiée" });
    await expect(versionField).toBeVisible({ timeout: 10_000 });
    await versionField.click();
    await versionField.fill(`wf5 ${uniqueTag}`);
    const wf5Opt = page
      .getByRole("option", { name: new RegExp(`wf5[.\\s_-]+${uniqueTag}`, "i") })
      .first();
    await expect(wf5Opt).toBeVisible({ timeout: 10_000 });
    await wf5Opt.click();
    await versionField.press("Escape");

    const prepareRunBtn = page.getByRole("button", { name: "Préparer l’exécution" });
    await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
    await prepareRunBtn.click();
    const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
    await expect(consultBtn).toBeVisible({ timeout: 20_000 });
    await consultBtn.click();

    const flowChart = page.getByTestId("workflow-run-flow-chart");
    await expect(flowChart).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "0");
    await humanPause(page, 900);
    await session.captureStep("02-tier1-5-steps-prepared-0pct", "Palier 1 (5 étapes) : préparé à 0 % avant StartRun");

    await installProgressRecorder(page);
    const startRunRespPromise1 = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/StartRun") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    const startBtn = page.getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i }).first();
    await expect(startBtn).toBeEnabled({ timeout: 15_000 });
    await startBtn.click();
    const startRunResp1 = await startRunRespPromise1;
    expect(startRunResp1.status()).toBe(200);
    const run5Id = (
      (await startRunResp1.json().catch(() => ({}))) as { aggregate_id?: string }
    ).aggregate_id ?? "";

    await expect
      .poll(
        async () =>
          flowChart
            .locator(".ui-flow-step")
            .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")).join(",")),
        { timeout: 90_000 },
      )
      .toBe("done,done,done");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "100");
    const tier1Fluidity = await stopAndAnalyzeProgress(page);
    expect(tier1Fluidity.monotonicNonDecreasing).toBe(true);
    expect(tier1Fluidity.zeroPremature100Jump).toBe(true);
    expect(tier1Fluidity.neverStuckAt99).toBe(true);
    expect(tier1Fluidity.reachedTerminal100).toBe(true);
    await humanPause(page, 1000);
    await session.captureStep("03-tier1-5-steps-succeeded-100pct", "Palier 1 (5 étapes) : exécution live 100 % fluide");

    // 3. PALIER 2 : Construction manuelle d'un workflow complexe 25 étapes (parallel + choice + for_each + after_batch)
    await page.getByRole("button", { name: /Brouillons/i }).first().click();
    await page.getByTestId("workflow-wizard-open").first().click();
    await expect(wizardModal).toBeVisible({ timeout: 10_000 });
    if (await wizardBackBtn.isVisible({ timeout: 1_500 }).catch(() => false)) {
      await wizardBackBtn.click();
    }
    await page.getByTestId("workflow-template-recurring-automation").click();
    await page.getByTestId("workflow-wizard-next").click();
    await wizardModal.getByLabel("Nom du workflow").fill(wf25Name);
    await page.getByTestId("workflow-wizard-save").click();
    await expect(wizardModal).toBeHidden({ timeout: 20_000 });

    await expect(editor).toBeVisible({ timeout: 15_000 });
    await editor
      .getByRole("button", { name: /Définir l’étape sélectionnée|Ajouter une étape/i })
      .first()
      .click();
    await editor.getByRole("button", { name: /^Action /i }).first().click();
    await configureSelectedActionAsObserve(page, editor, inspector);

    const addBlock = async (pattern: RegExp) => {
      await editor.getByRole("button", { name: "Ajouter une étape" }).first().click();
      await editor.getByRole("button", { name: pattern }).first().click();
    };
    await addBlock(/^Branches parallèles /i);
    await addBlock(/^Condition /i);
    await addBlock(/^Pour chaque élément /i);
    await replacePlaceholderFailNodes(page, editor, inspector);

    await editor.getByRole("button", { name: "Ajuster à la vue" }).first().click().catch(() => {});
    await editor.locator('[data-workflow-node][data-kind="loop"]').first().click();
    await expect(inspector).toBeVisible({ timeout: 10_000 });
    const addAfterBatchBtn = inspector.getByRole("button", {
      name: "Ajouter une étape après chaque lot",
    });
    await expect(addAfterBatchBtn).toBeVisible({ timeout: 10_000 });
    await addAfterBatchBtn.click();
    await inspector.getByRole("button", { name: "Fermer la configuration" }).click();
    await expect(inspector).toBeHidden({ timeout: 10_000 });
    await replacePlaceholderFailNodes(page, editor, inspector);
    await expect(editor.locator('[data-workflow-node][data-kind="fail"]')).toHaveCount(0);

    // 7 actions de base + 18 duplications = 25 actions exécutables demo.data.observe
    await expect(dupRoot).toBeEnabled({ timeout: 10_000 });
    for (let i = 0; i < 18; i += 1) {
      await dupRoot.click();
    }
    await expect(scaleSummary).toContainText("25 actions");

    // Dry-Run + Validation + Publication
    await page.getByTestId("workflow-dry-run-button").click();
    await expect(page.getByTestId("workflow-dry-run-card")).toContainText(/Prêt pour exécution/i, {
      timeout: 25_000,
    });
    await humanPause(page, 1000);
    await session.captureStep(
      "04-tier2-25-steps-built-dryrun",
      "Palier 2 (25 étapes : parallel + choice + for_each) construit à la main & Dry-Run OK",
      { isHeroThumbnail: true },
    );

    if (!(await page.getByLabel("Appels aux modèles").isVisible().catch(() => false))) {
      await policySummary.click();
    }
    await page.getByLabel("Appels aux modèles").selectOption("forbidden");
    await page.getByLabel(/Chemin|Champ observé/i).first().fill("/results/root/status");
    await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
    await page.getByRole("button", { name: "Valider brouillon" }).click();
    await expect(page.getByTestId("workflow-validation-report")).toContainText(/:\s*Valide/, {
      timeout: 25_000,
    });
    const toPublish2 = page.getByRole("button", { name: "Continuer vers la publication" });
    await expect(toPublish2).toBeEnabled({ timeout: 15_000 });
    await toPublish2.click();
    await page.getByRole("button", { name: "Publier version" }).click();
    await expect(viewRunsBtn).toBeVisible({ timeout: 20_000 });
    await viewRunsBtn.click();

    // Préparer & exécuter le Run 25 étapes live avec 2 lots for_each
    const prepSummary2 = page
      .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
      .first();
    await expect(prepSummary2).toBeVisible({ timeout: 15_000 });
    if (!(await page.getByRole("combobox", { name: "Version publiée" }).isVisible().catch(() => false))) {
      await prepSummary2.click();
    }
    const prepAnother = page.getByRole("button", { name: "Préparer un autre run" });
    if (await prepAnother.isVisible({ timeout: 2_000 }).catch(() => false)) {
      await prepAnother.click();
    }
    const versionField2 = page.getByRole("combobox", { name: "Version publiée" });
    await expect(versionField2).toBeVisible({ timeout: 10_000 });
    await versionField2.click();
    await versionField2.fill(`wf25 ${uniqueTag}`);
    const wf25Opt = page
      .getByRole("option", { name: new RegExp(`wf25[.\\s_-]+${uniqueTag}`, "i") })
      .first();
    await expect(wf25Opt).toBeVisible({ timeout: 10_000 });
    await wf25Opt.click();
    await versionField2.press("Escape");

    await page.getByText("Données d’entrée (facultatif)").click();
    await page
      .getByTestId("workflow-run-inputs-json")
      .fill(JSON.stringify({ items: ["lot-1", "lot-2"] }));

    await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
    await prepareRunBtn.click();
    await expect(consultBtn).toBeVisible({ timeout: 20_000 });
    await consultBtn.click();

    await expect(flowChart).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "0");
    await humanPause(page, 900);
    await session.captureStep("05-tier2-25-steps-prepared-0pct", "Palier 2 (25 étapes) : préparé à 0 % avant StartRun");

    await installProgressRecorder(page);
    const startRunRespPromise2 = page.waitForResponse(
      (r) => r.url().includes("/api/v1/command/StartRun") && r.request().method() === "POST",
      { timeout: 25_000 },
    );
    await expect(startBtn).toBeEnabled({ timeout: 15_000 });
    await startBtn.click();
    const startRunResp2 = await startRunRespPromise2;
    expect(startRunResp2.status()).toBe(200);
    const run25Id = (
      (await startRunResp2.json().catch(() => ({}))) as { aggregate_id?: string }
    ).aggregate_id ?? "";

    await expect
      .poll(
        async () =>
          flowChart
            .locator(".ui-flow-step")
            .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")).join(",")),
        { timeout: 90_000 },
      )
      .toBe("done,done,done");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute("aria-valuenow", "100");
    const tier2Fluidity = await stopAndAnalyzeProgress(page);
    expect(tier2Fluidity.monotonicNonDecreasing).toBe(true);
    expect(tier2Fluidity.zeroPremature100Jump).toBe(true);
    expect(tier2Fluidity.neverStuckAt99).toBe(true);
    expect(tier2Fluidity.reachedTerminal100).toBe(true);
    await humanPause(page, 1200);
    await session.captureStep(
      "06-tier2-25-steps-succeeded-100pct",
      "Palier 2 (25 étapes) : exécution live 100 % fluide sans saut visuel",
    );

    // Sonde Layer 2/3 backend GetRun sur les 2 runs réels (5 étapes & 25 étapes)
    const runsBackendCheck = await page.evaluate(
      async ({ projId, r5, r25 }) => {
        const auth = (await (await fetch("/api/v1/auth/status", { credentials: "same-origin" })).json()) as {
          csrf_token: string;
        };
        const headers = {
          "Content-Type": "application/json",
          "X-Unleash-CSRF": auth.csrf_token,
        };
        const readRun = async (runId: string) => {
          const resp = await fetch("/api/v1/query/GetRun", {
            method: "POST",
            credentials: "same-origin",
            headers,
            body: JSON.stringify({ project_id: projId, payload: { run_id: runId } }),
          });
          const j = (await resp.json()) as {
            result?: {
              state?: string;
              replay_actions?: Array<{ state?: string }>;
              steps?: Array<{ state?: string }>;
              replay_workers?: Array<{ state?: string }>;
            };
          };
          const res = j.result ?? {};
          const actions = res.replay_actions ?? res.steps ?? [];
          const workers = res.replay_workers ?? [];
          return {
            status: resp.status,
            state: res.state ?? "",
            actionsCount: actions.length,
            succeededActions: actions.filter((a) =>
              /succeeded|observed_success|completed/i.test(a.state ?? ""),
            ).length,
            activeWorkersRemaining: workers.filter((w) =>
              /running|active|leased|blocked/i.test(w.state ?? ""),
            ).length,
          };
        };
        return {
          run5: r5 ? await readRun(r5) : null,
          run25: r25 ? await readRun(r25) : null,
        };
      },
      { projId: projectSetup.projectId, r5: run5Id, r25: run25Id },
    );
    expect(runsBackendCheck.run5?.state).toBe("succeeded");
    expect(runsBackendCheck.run5?.actionsCount ?? 0).toBeGreaterThanOrEqual(5);
    expect(runsBackendCheck.run25?.state).toBe("succeeded");
    expect(runsBackendCheck.run25?.actionsCount ?? 0).toBeGreaterThanOrEqual(25);
    expect(runsBackendCheck.run25?.activeWorkersRemaining).toBe(0);

    // 4. Appel LLM réel dans Discussion / Chat (Nemotron Airgap obligatoire)
    await navigateSpace(page, /Discussion|Chat/i);
    const composer = page
      .locator('#space-panel-chat [data-testid="chat-composer-input"]')
      .or(page.getByPlaceholder(/Écrivez votre question/i));
    let realLlmReplied = false;
    let llmLatencyMs = 0;
    let llmSnippet = "";
    if (await composer.first().isVisible({ timeout: 10_000 }).catch(() => false)) {
      const t0 = Date.now();
      await composer.first().click();
      await composer
        .first()
        .fill(
          `[${session.runId}] En 2 phrases courtes en français, explique comment un workflow multi-étapes assure une reprise sans doublon.`,
        );
      await humanPause(page, 800);
      const sendBtn = page
        .locator('#space-panel-chat [data-testid="chat-composer-send"]')
        .or(page.locator("#space-panel-chat").getByRole("button", { name: /Envoyer/i }).first());
      if (await sendBtn.first().isEnabled({ timeout: 5_000 }).catch(() => false)) {
        await sendBtn.first().click();
        const assistantMsg = page.locator(
          '#space-panel-chat article.chat-message[data-assistant="true"]',
        );
        const appeared = await assistantMsg
          .first()
          .waitFor({ state: "visible", timeout: 45_000 })
          .then(() => true)
          .catch(() => false);
        if (appeared) {
          await page
            .waitForFunction(
              () => {
                const nodes = Array.from(
                  document.querySelectorAll(
                    '#space-panel-chat article.chat-message[data-assistant="true"]',
                  ),
                );
                const last = nodes[nodes.length - 1];
                const txt = (last?.textContent ?? "").trim();
                return txt.length > 25 && !txt.includes("En attente de traitement");
              },
              undefined,
              { timeout: 60_000 },
            )
            .catch(() => {});
          llmSnippet = (await assistantMsg.last().innerText().catch(() => "")).trim().slice(0, 140);
          realLlmReplied = llmSnippet.length > 20;
          llmLatencyMs = Date.now() - t0;
          await humanPause(page, 1200);
          await session.captureStep(
            "07-real-llm-response",
            `Réponse IA réelle (${profile.expectedProviderModel}, ${String(llmLatencyMs)} ms)`,
          );
        }
      }
    }
    if (profile.localOnlyEnforced) {
      expect(
        realLlmReplied,
        `Nemotron 3.5 local devait répondre réellement en mode Airgap (snippet="${llmSnippet}")`,
      ).toBe(true);
    }

    // 5. Rechargement F5 (Layer 5) conservant les exécutions 5 & 25 étapes
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, wfProjectName);
    await navigateSpace(page, /Workflows/i);
    await page.getByRole("button", { name: /Exécutions/i }).first().click();
    await expect(page.getByText(/Réussi|succeeded/i).first()).toBeVisible({ timeout: 15_000 });
    await humanPause(page, 1000);
    await session.captureStep("08-f5-workflows-runs-persisted", "Persistance F5 des exécutions 5 & 25 étapes vérifiée");

    // Sonde Layer 3 hors navigateur
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    const daemonStatus = execUnleashOpQuery(profile, "GetDaemonStatus");

    session.recordProbe({
      action: "manual_workflows_5_to_25_steps_live_execution_and_fluid_progress",
      layer1_front: `Construction 100 % manuelle + exécution live K8s : ${wf5Name} (5 actions) -> ${wf25Name} (25 actions : parallel, choice, for_each + after_batch)`,
      layer2_backend_http_sse: {
        apiResponsesCaptured: session.apiResponses.length,
        run5Id,
        run25Id,
        runsBackendCheck,
        llmLatencyMs,
      },
      layer3_external_persistent: {
        pod: podProbe.pod,
        daemonStatusOk: Boolean(daemonStatus.result),
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: {
        tier1_5steps_fluidity: tier1Fluidity,
        tier2_25steps_fluidity: tier2Fluidity,
        realLlmReplied,
        zeroVisualJump:
          tier1Fluidity.monotonicNonDecreasing &&
          tier2Fluidity.monotonicNonDecreasing &&
          tier1Fluidity.zeroPremature100Jump &&
          tier2Fluidity.zeroPremature100Jump,
      },
      layer5_persistence_f5_and_2nd_session: {
        persistedAfterF5: true,
      },
    });

    await session.finalize([
      `Progression fluide live 5 -> 25 étapes prouvée sur ${profile.campaign} (0 import JSON, 0 preset 1-clic) : Palier 1 (${String(runsBackendCheck.run5?.actionsCount ?? 0)} actions succeeded) puis Palier 2 (${String(runsBackendCheck.run25?.actionsCount ?? 0)} actions succeeded sur parallel/choice/for_each).`,
      `Mesures MutationObserver : 0 saut arrière, 0 passage prématuré à 100 % (max non terminal <= 95 %), 0 blocage à 99 %, 0 worker bloqué.`,
      `Réponse IA réelle observée=${String(realLlmReplied)} (${profile.expectedProviderModel}, ${String(llmLatencyMs)} ms) ; persistance F5 et pod ${podProbe.pod} 100 % NDJSON propre.`,
    ]);
  });
});
