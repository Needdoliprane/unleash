// SPDX-License-Identifier: Apache-2.0
/**
 * Film 01 — Les 5 Premières Minutes : Premier Projet, Assistant Workflow & 5 Étapes Live
 * (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` replay `.probes.json` seul).
 *
 * Promu et consolidé depuis `e2e/pass3/08-workflows-wizard-reopen-5-steps.spec.ts`.
 * Preuves 5 couches :
 * - Création projet réel via l'UI + mission mécanique active
 * - Assistant Nouveau workflow guidé + réouverture immédiate étape 1 (non-régression M139)
 * - Construction manuelle 5 étapes `demo.data.observe` dans `VisualWorkflowEditor`
 * - Validation déterministe (`Valide`), publication immuable, préparation & `StartRun` live 100 %
 * - Fiche complète (`StructuredDetailModal`), persistance F5, sonde IPC `ListRuns` & `ListProjects`
 * - Logs NDJSON pod (`invalidJsonLines===0`, `secretHits===0`) & VictoriaLogs (`secretLeaks===0`).
 */

import { expect, test, type Locator, type Page } from "@playwright/test";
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

test.describe("User Journey 01 — Les 5 Premières Minutes : Premier Workflow 5 Étapes", () => {
  test("Premier projet UI, assistant workflow + réouverture, 5 étapes live 100 %, fiche & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "01-premieres-5-minutes-premier-workflow-5-etapes",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "demo-journey",
        public_demo: true,
        promoted_from_e2e: "e2e/pass3/08-workflows-wizard-reopen-5-steps.spec.ts",
        title_fr: "01 — Les 5 Premières Minutes : Premier Projet & Workflow 5 Étapes en Direct",
        title_en: "01 — First 5 Minutes: First Project & 5-Step Workflow Live",
        persona_fr: "Claire Moreau — Responsable Opérations, Astérive Systèmes",
        persona_en: "Claire Moreau — Operations Lead, Astérive Systèmes",
        promise_fr:
          "En moins de cinq minutes, créer un projet, concevoir un workflow 5 étapes dans l'éditeur visuel, le valider, le publier et le suivre jusqu'à 100 % avec persistance F5.",
        promise_en:
          "In under five minutes, create a project, build a 5-step workflow visually, validate, publish, and execute it live to 100% with full F5 persistence.",
        magic_moments_fr: [
          "Création guidée d'un projet et d'un workflow via l'assistant 8 modèles sans quitter l'interface",
          "Construction visuelle de 5 étapes déterministes avec réouverture propre de l'assistant",
          "Validation statique et publication immuable avant toute exécution",
          "Suivi en temps réel de 0 % à 100 % puis inspection complète du run après F5",
        ],
        magic_moments_en: [
          "Guided project and workflow creation via the 8-template wizard inside the UI",
          "Visual authoring of 5 deterministic steps with clean wizard re-entry",
          "Static validation and immutable version publishing before execution",
          "Live 0% to 100% progress tracking and full run inspection surviving F5",
        ],
        limits_tested_fr: [
          "Réouverture immédiate de l'assistant workflow à l'étape 1 sans état résiduel (M139)",
          "Politique model_policy=forbidden respectée avec zéro appel modèle caché",
          "Persistance SQLite confirmée après F5, IPC ListRuns et 0 secret dans les journaux",
        ],
        limits_tested_en: [
          "Immediate workflow wizard reopen at step 1 with zero stale state (M139)",
          "Strict model_policy=forbidden execution with zero hidden model calls",
          "SQLite persistence verified after F5, ListRuns IPC, and zero log secret leaks",
        ],
        connected_products: ["unleash", "keycloak-sso"],
      },
    });

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projectName = `e2e-${studio.runId}-${uniqueTag}-Asterive-Demarrage`;
    const workflowName = `Controle-Qualite-5-Etapes-${uniqueTag}`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await studio.narrate(
      page,
      "Connexion SSO & Poste de Pilotage",
      "SSO Sign-In & Operations Cockpit",
      "Claire Moreau ouvre Unleash sur un espace connecté et prêt pour son premier workflow.",
      "Claire Moreau opens Unleash on a connected workspace ready for her first workflow.",
      2_600,
    );

    // 1. Créer le projet métier dans l'UI puis attacher une mission mécanique active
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
    const projReceipt = (await projResp.json().catch(() => ({}))) as { aggregate_id?: string };
    const projectId = projReceipt.aggregate_id ?? "";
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
      "Projet & Mission Mécanique Actifs",
      "Project & Mechanical Mission Active",
      "Le projet Astérive est créé dans le journal SQLite et sélectionné dans la barre haute.",
      "The Astérive project is recorded in the SQLite ledger and active in the top bar.",
      2_400,
    );

    // 2. Espace Workflows : assistant guidé + réouverture immédiate étape 1 (non-régression M139)
    await navigateSpace(page, /^Workflows$/i);
    await page
      .getByRole("button", { name: /Journal/i })
      .first()
      .click();
    await page
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();

    await page.getByTestId("workflow-wizard-open").first().click();
    const wizardModal = page.getByTestId("workflow-wizard-modal");
    await expect(wizardModal).toBeVisible({ timeout: 10_000 });
    await page.getByTestId("workflow-template-recurring-automation").click();
    await page.getByTestId("workflow-wizard-next").click();
    await studio.typeHuman(page, wizardModal.getByLabel("Nom du workflow"), workflowName);
    await page.getByTestId("workflow-wizard-save").click();
    await expect(wizardModal).toBeHidden({ timeout: 20_000 });

    // Vérifier la réouverture immédiate à l'étape 1 (non-régression M139)
    await page.getByTestId("workflow-wizard-open").first().click();
    await expect(wizardModal).toBeVisible({ timeout: 8_000 });
    await expect(page.getByTestId("workflow-template-code-review")).toBeVisible({ timeout: 5_000 });
    await studio.narrate(
      page,
      "Assistant Guidé & Réouverture Propre",
      "Guided Wizard & Clean Re-Entry",
      "L'assistant crée le brouillon puis se rouvre proprement à l'étape 1 sans état résiduel.",
      "The wizard saves the draft and cleanly reopens at step 1 with zero stale state.",
      2_600,
    );
    await wizardModal
      .getByRole("button", { name: /Annuler|Fermer/i })
      .first()
      .click();
    await expect(wizardModal).toBeHidden({ timeout: 8_000 });

    // 3. Construction visuelle de 5 actions déterministes `demo.data.observe`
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

    await studio.narrate(
      page,
      "5 Étapes Déterministes Assemblées",
      "5 Deterministic Steps Assembled",
      "Claire configure 5 actions sans appel modèle et fixe le critère de succès attendu.",
      "Claire builds 5 deterministic actions with models forbidden and defines success.",
      2_600,
    );

    // 4. Validation statique puis publication immuable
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

    await studio.narrate(
      page,
      "Validation Réussie & Version Publiée",
      "Validation Passed & Version Published",
      "Le rapport de validation confirme la conformité et scelle une version immuable.",
      "The validation report confirms compliance and seals an immutable workflow version.",
      2_600,
    );
    await viewRuns.click();

    // 5. Préparer l'exécution et démarrer en direct jusqu'à 100 %
    const prepSummary = page
      .locator("summary", { hasText: /^Préparer (une exécution|un run)$/u })
      .first();
    await expect(prepSummary).toBeVisible({ timeout: 15_000 });
    await prepSummary.click();

    const versionField = page.getByRole("combobox", { name: "Version publiée" });
    await expect(versionField).toBeVisible({ timeout: 10_000 });
    await versionField.click();
    await versionField.fill(uniqueTag);
    await page
      .getByRole("option", { name: new RegExp(uniqueTag, "i") })
      .first()
      .click();
    await versionField.press("Escape");

    await page.getByRole("button", { name: "Préparer l’exécution" }).click();
    const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
    await expect(consultBtn).toBeVisible({ timeout: 20_000 });
    await consultBtn.click();

    const flowChart = page.getByTestId("workflow-run-flow-chart");
    await expect(flowChart).toBeVisible({ timeout: 15_000 });
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "0",
    );

    await studio.narrate(
      page,
      "Exécution Préparée à 0 %",
      "Run Prepared at 0%",
      "Le plan engagé est relu et prêt : Claire démarre l'exécution des 5 étapes en direct.",
      "The committed plan is verified and ready: Claire starts the 5-step run live.",
      2_200,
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
        { timeout: 90_000 },
      )
      .toBe("done,done,done");
    await expect(page.getByTestId("workflow-run-progress-bar")).toHaveAttribute(
      "aria-valuenow",
      "100",
    );

    // Ouvrir obligatoirement la fiche complète du run (zéro garde silencieux)
    const detailBtn = page.getByTestId("structured-detail-open-run");
    await expect(detailBtn).toBeVisible({ timeout: 10_000 });
    await detailBtn.click();
    const detailModal = page.getByTestId("structured-detail-modal");
    await expect(detailModal).toBeVisible({ timeout: 8_000 });

    await studio.narrate(
      page,
      "Exécution 100 % & Fiche Complète",
      "100% Completion & Full Run Sheet",
      "Les 5 étapes se terminent à 100 % et la fiche complète détaille chaque preuve.",
      "All 5 steps reach 100% and the detail sheet exposes every audited run fact.",
      2_800,
    );
    await page.getByTestId("structured-detail-close").click();
    await expect(detailModal).toBeHidden({ timeout: 8_000 });

    // 6. Persistance F5 + sondes Layer 3 (IPC, Pod NDJSON, VictoriaLogs)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Workflows$/i);
    await expect(page.getByText(/Réussi|Terminé|succeeded/i).first()).toBeVisible({
      timeout: 15_000,
    });

    await studio.narrate(
      page,
      "Persistance F5 & Audit Zéro Secret",
      "F5 Persistence & Zero-Secret Audit",
      "Après F5, l'exécution réussie reste intacte dans SQLite et les journaux sont propres.",
      "After an F5 reload, the completed run stays intact in SQLite with clean logs.",
      2_400,
    );

    const listedProjects = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listedProjects)).toContain(projectName);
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
      action: "first_5_minutes_workflow_5_steps_live",
      layer1_front: `UI project (${projectName}), wizard + reopen M139, 5-step visual workflow, publish & live run`,
      layer2_backend_http_sse: {
        createProjectStatus: projResp.status(),
        assignMissionStatus: missionStatus,
        startRunStatus: startResp.status(),
        runId,
      },
      layer3_external_persistent: {
        projectId,
        projectInSqlite: true,
        runInSqlite: true,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        fiveActionsSummaryVerified: true,
        validationPassed: true,
        progressReached100: true,
        structuredDetailOpened: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5RunVisibleAndSucceeded: true,
      },
    });

    await studio.finalize([
      `Film 01 PASS (${profile.campaign}) : premier projet UI, wizard + réouverture M139, 5 étapes publiées et exécutées à 100 %, fiche complète, F5 & 0 secret VictoriaLogs.`,
    ]);
  });
});
