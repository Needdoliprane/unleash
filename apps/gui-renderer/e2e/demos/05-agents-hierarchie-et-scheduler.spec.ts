// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

test.describe("Demo 05 — Hiérarchie d'Agents N+2/N+1/N, Délégation & Scheduler", () => {
  test("hiérarchie N+2/N+1/N peuplée, délégation live d'un agent N, missions/échanges, jauge 5/50 et budgets", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-05`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "05-agents-hierarchie-et-scheduler");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      await demo.goToSpace("agents");

      // 1. Vérifier l'arbre hiérarchique peuplé (N+2 / N+1 / N)
      await expect(page.getByText(/N\+2/).first()).toBeVisible({ timeout: 15_000 });
      await expect(page.getByText(/N\+1/).first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        1,
        "agents-hierarchy-seeded",
        "Hiérarchie N+2 / N+1 / N initiale dans AgentsSpace",
      );

      // 2. Ouvrir le formulaire de délégation et déléguer un nouvel agent N en direct
      const addAgentBtn = page.getByRole("button", { name: "Ajouter un agent" }).first();
      await expect(addAgentBtn).toBeVisible({ timeout: 10_000 });
      await addAgentBtn.click();

      const delegationModeBtn = page.getByRole("button", { name: "Déléguer un mandat" });
      await expect(delegationModeBtn).toBeVisible({ timeout: 10_000 });
      await delegationModeBtn.click();

      const delForm = page.locator('form[aria-label="Déléguer une mission à un agent"]').first();
      await expect(delForm).toBeVisible({ timeout: 15_000 });

      const levelSelect = delForm.getByLabel("Niveau de responsabilité");
      if (await levelSelect.isVisible().catch(() => false)) {
        await levelSelect.selectOption("N");
      }

      const parentCombo = delForm.getByRole("combobox", { name: "Agent de rattachement" });
      await expect(parentCombo).toBeVisible({ timeout: 10_000 });
      await parentCombo.locator("..").getByRole("button", { name: "Afficher les choix" }).click();
      const parentOption = page.getByRole("option").filter({ hasText: /N\+1/i }).first();
      await expect(parentOption).toBeVisible({ timeout: 10_000 });
      await parentOption.click();
      await parentCombo.press("Escape");

      const roleCombo = delForm.getByRole("combobox", { name: "Rôle publié" });
      await expect(roleCombo).toBeVisible({ timeout: 10_000 });
      await roleCombo.locator("..").getByRole("button", { name: "Afficher les choix" }).click();
      const roleOption = page.getByRole("option", { name: /auditeur-finops/i }).first();
      await expect(roleOption).toBeVisible({ timeout: 10_000 });
      await roleOption.click();
      await roleCombo.press("Escape");

      const scopeCombo = delForm.getByRole("combobox", { name: "Périmètre autorisé" });
      await expect(scopeCombo).toBeVisible({ timeout: 10_000 });
      await expect
        .poll(async () => (await scopeCombo.inputValue()).trim().length, { timeout: 15_000 })
        .toBeGreaterThan(0);

      await delForm
        .getByRole("textbox", { name: "Résultat attendu" })
        .fill("Vérifier les quotas horaires et les écarts coûts des fournisseurs locaux.");
      await humanPause(page, 1100);
      await demo.captureStep(
        2,
        "agent-delegation-form",
        "Formulaire de délégation rempli (niveau N -> N+1/N+2)",
      );

      const submitAgentBtn = delForm.getByRole("button", { name: /Créer l’agent/i }).first();
      await expect(submitAgentBtn).toBeEnabled({ timeout: 10_000 });
      const [createAgentResp] = await Promise.all([
        page.waitForResponse(
          (res) =>
            res.url().includes("/api/v1/command/CreateAgent") && res.request().method() === "POST",
          { timeout: 15_000 },
        ),
        submitAgentBtn.click(),
      ]);
      const createAgentReqBody = createAgentResp.request().postData() ?? "";
      const createAgentRespBody = await createAgentResp.text();
      expect(
        createAgentResp.status(),
        `CreateAgent HTTP ${String(createAgentResp.status())}: req=${createAgentReqBody} resp=${createAgentRespBody}`,
      ).toBeLessThan(400);

      await expect(
        page
          .locator('[role="status"]')
          .filter({ hasText: /Acceptée|Terminée|accepted|completed|CreateAgent/i })
          .first(),
      ).toBeVisible({
        timeout: 20_000,
      });
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "agent-delegated-in-tree",
        "Nouvel agent N créé et rattaché dans la hiérarchie",
      );

      // 3. MissionsSpace (objectifs, échanges N+2/N+1, dépendances)
      await demo.goToSpace("conversations");
      await expect(page.getByText(/Objectif|Mission|Conformité|FinOps/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "missions-exchanges-dependencies",
        "MissionsSpace — objectifs, échanges et dépendances",
      );

      // 4. OverviewSpace (CapacityGaugeChart 5/50) + Paramètres Budgets
      await demo.goToSpace("overview");
      const capGauge = page.getByTestId("capacity-gauge-chart");
      await expect(capGauge).toBeVisible({ timeout: 15_000 });
      await expect(capGauge).toContainText(/5\s*sur\s*50|5\s*\/\s*50|5 places/i);
      await humanPause(page, 1300);

      await demo.goToSpace("settings");
      await page
        .getByRole("tab", { name: /Budgets/i })
        .first()
        .click();
      const budgetChart = page.getByTestId("budget-allocation-chart");
      await expect(budgetChart).toBeVisible({ timeout: 15_000 });
      await expect(budgetChart).toContainText(/1 politique|politique active/i);
      await humanPause(page, 1400);
      await demo.captureStep(
        5,
        "capacity-5-50-and-budget-policy",
        "Répartition budgétaire et jauge d'admission globale",
      );

      await demo.finalize(context, {
        title: "05 — Hiérarchie d'Agents N+2/N+1/N & Scheduler",
        promise:
          "Organisation hiérarchique N+2/N+1/N, délégation live d'un nouvel agent N rattaché à son supérieur, coordination des missions, admission globale bornée (5/50) et politique budgétaire active.",
        deploymentMode: "Local natif (unleashd + Scheduler Admission 5/50)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "05-agents-hierarchie-et-scheduler.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
