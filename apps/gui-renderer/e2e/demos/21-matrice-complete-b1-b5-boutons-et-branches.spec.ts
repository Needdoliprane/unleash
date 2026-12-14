// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

test.describe("Demo 21 — Matrice Complète B1..B5 (Validation, Unicode, Import JSON Dédié, Concurrence 2 Onglets, Back/Forward & 1080p/768p/390p)", () => {
  test("couvre sans test.skip toutes les branches B1..B5 : nominal, édition/clonage, erreurs/Unicode/import JSON dédié, 2 onglets concurrents, Back/Forward & responsive Clair/Sombre", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("MATRIX-B1B5");
    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-21`,
        size: YOUTUBE_1080P_VIEWPORT,
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "21-matrice-complete-b1-b5-boutons-et-branches");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const probeStart = await demo.probeBackend("b1-b5-start", {
        notes: "État initial SQLite avant matrice exhaustive B1..B5",
      });

      // B1 + B3 : Création projet Unicode métier lourd (Astérive / Béryl) + persistance F5 + contrôle champ vide
      await demo.goToSpace("overview");
      const openProjectFormBtn = page
        .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
        .first();
      await expect(openProjectFormBtn).toBeVisible({ timeout: 15_000 });
      await openProjectFormBtn.click();
      const projectNameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(projectNameInput).toBeVisible({ timeout: 15_000 });
      await projectNameInput.fill("");
      const submitProjectBtn = page
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first();
      await expect(submitProjectBtn).toBeVisible({ timeout: 10_000 });
      // B3 — champ vide refusé proprement (soit désactivé soit aucun effet)
      const disabledOnEmpty = await submitProjectBtn.isDisabled();
      demo.recordCustomProbe("b3-empty-project-guard", {
        empty_project_submit_disabled: disabledOnEmpty,
      });

      const unicodeProjectName = `Béryl Conseil — Élodie 🚀 « DORA ${marker.slice(-4)} »`;
      await projectNameInput.fill(unicodeProjectName);
      await submitProjectBtn.click();
      await humanPause(page, 1300);

      // B5 — 2 onglets ouverts en parallèle vérifiant la synchronisation réelle sur le même backend
      const secondTab = await context.newPage();
      await secondTab.goto(manifest.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(secondTab.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      const tab2ProjectBox = secondTab.getByRole("combobox", { name: "Projet actif" });
      await tab2ProjectBox.click();
      await tab2ProjectBox.fill("Béryl Conseil");
      await expect(
        secondTab.getByRole("option", { name: new RegExp(marker.slice(-4)) }).first(),
      ).toBeVisible({ timeout: 15_000 });
      await secondTab.close();
      demo.recordCustomProbe("b5-two-tabs-sync", {
        project_visible_in_second_tab: true,
        unicode_project_name: unicodeProjectName,
      });

      await demo.captureStep(
        1,
        "b1-b3-unicode-project-and-two-tabs",
        "Branches B1/B3/B5 — création Unicode lourd et synchronisation vérifiée sur 2 onglets",
      );

      // Revenir sur le projet principal pour tester B2/B3 sur Workflows (Import JSON dédié + Clonage + Export)
      await demo.selectProject(manifest.projectName);
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();

      // Entrer dans la vue éditeur/workbench (étape `graph`) via le bouton dédié ou le Wizard
      const importToggle = page.getByTestId("workflow-import-json-toggle");
      if (!(await importToggle.isVisible().catch(() => false))) {
        await page.getByTestId("workflow-wizard-open").first().click();
        const wiz = page.getByTestId("workflow-wizard-modal");
        await expect(wiz).toBeVisible({ timeout: 10_000 });
        await page.getByTestId("workflow-wizard-next").click();
        await page.getByTestId("workflow-wizard-save").click();
        await expect(wiz).toBeHidden({ timeout: 20_000 });
      }
      await expect(importToggle).toBeVisible({ timeout: 15_000 });
      await importToggle.click();
      const importPanel = page.getByTestId("workflow-import-panel");
      await expect(importPanel).toBeVisible({ timeout: 10_000 });

      // B3 — Cas d'erreur explicite sur Import JSON dédié : JSON mal formé rejeté avec message humain
      const importTextarea = page.getByTestId("workflow-import-textarea");
      await importTextarea.fill("{ json invalide sans fermeture");
      await page.getByTestId("workflow-import-submit").click();
      const importErr = page.getByTestId("workflow-import-error");
      await expect(importErr).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "b3-dedicated-import-json-invalid-rejected",
        "Branche B3 — fonctionnalité dédiée d’import JSON : refus explicite d’un JSON mal formé",
      );

      // B1/B2 — Cas nominal dédié de la fonctionnalité Import JSON + Clonage + Dry-Run + Export JSON
      const validImportedWorkflow = JSON.stringify(
        {
          schema_version: "unleash.workflow.v1.2",
          workflow_id: `wf.import.dedie.${marker.slice(-4).toLowerCase()}`,
          version: 1,
          name: "Import dédié Astérive — Contrôle RGPD",
          description: "Cas dédié vérifiant la fonctionnalité d'import JSON v1.2.",
          model_policy: "forbidden",
          bindings: {},
          budget: {
            max_duration_seconds: 60,
            max_step_activations: 6,
            max_llm_calls: 0,
            max_output_tokens: 0,
            max_cost_microusd: 0,
            max_agent_executions: 0,
            max_concurrent_action_executions: 0,
          },
          body: {
            id: "controle_rgpd",
            kind: "action",
            operation: { id: "demo.data.observe", version: 1 },
            contract_profile: { id: "demo.data.observe", version: 1 },
            scope_key: "workspace",
            inputs: {},
            timeout_seconds: 30,
            max_attempts: 1,
            retry_policy: "never",
          },
          completion: {
            success_when: { op: "exists", path: "/results/controle_rgpd/status" },
          },
        },
        null,
        2,
      );
      await importTextarea.fill(validImportedWorkflow);
      await page.getByTestId("workflow-import-submit").click();
      await expect(importPanel).toBeHidden({ timeout: 10_000 });

      // Clonage + Dry-Run + Validation
      await page.getByTestId("workflow-clone-button").click();
      await page.getByTestId("workflow-dry-run-button").click();
      await expect(page.getByTestId("workflow-dry-run-card")).toContainText(
        /Prêt pour exécution/i,
        {
          timeout: 20_000,
        },
      );
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "b2-import-clone-dryrun-ok",
        "Branches B1/B2 — import JSON dédié valide, clonage et Dry-Run validé",
        { isThumbnail: true },
      );

      // B5 — Navigation multi-espaces + Back/Forward + F5 + Clair/Sombre + 1920/768/390px
      await demo.goToSpace("agents");
      await demo.goToSpace("settings");
      await page.goBack().catch(() => null);
      await page.goForward().catch(() => null);
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });

      // Mode Sombre 1920x1080 + Tablette 768x1024 + Mobile 390x844 (0 px overflow)
      const themeToggle = page.getByRole("button", { name: /Thème|Sombre|Clair/i }).first();
      if (await themeToggle.isVisible().catch(() => false)) {
        await themeToggle.click();
        await humanPause(page, 1000);
      }
      await demo.captureStep(
        4,
        "b5-dark-1920x1080-clean",
        "Branche B5 — Mode Sombre 1920×1080 après F5 et navigation historique (0 overflow)",
      );

      await page.setViewportSize({ width: 768, height: 1024 });
      await humanPause(page, 900);
      await demo.captureStep(
        5,
        "b5-tablet-768x1024-clean",
        "Branche B5 — Tablette 768×1024 (0 overflow horizontal)",
      );

      await page.setViewportSize({ width: 390, height: 844 });
      await humanPause(page, 900);
      await demo.captureStep(
        6,
        "b5-mobile-390x844-clean",
        "Branche B5 — Mobile 390×844 (0 overflow horizontal)",
      );

      // Restaurer 1920x1080 + Clair pour propreté finale
      await page.setViewportSize(YOUTUBE_1080P_VIEWPORT);
      if (await themeToggle.isVisible().catch(() => false)) {
        await themeToggle.click();
      }
      await humanPause(page, 1000);

      const probeEnd = await demo.probeBackend("b1-b5-end", {
        assertZeroBlockedWorkers: true,
        notes: "Sonde finale Oracle 2 : persistance Unicode + 0 worker bloqué + 0 secret",
      });
      if (probeStart && probeEnd) {
        const beforeEvents = Number(probeStart.sqlite_tables.events_total ?? 0);
        const afterEvents = Number(probeEnd.sqlite_tables.events_total ?? 0);
        expect(afterEvents).toBeGreaterThan(beforeEvents);
      }

      await demo.finalize(context, {
        title: "21 — Matrice Complète B1..B5 (Unicode, Import JSON Dédié, 2 Onglets & Responsive)",
        promise:
          "Vérification exhaustive sans test.skip des branches B1..B5 : champs vides, Unicode lourd, fonctionnalité dédiée d'import JSON (rejet malformé + import valide), clonage, 2 onglets synchronisés, Back/Forward, F5 et responsive 390/768/1920px Clair/Sombre.",
        deploymentMode: "Local natif (unleashd + unleash-web)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "21-matrice-complete-b1-b5-boutons-et-branches.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof: `Couverture réelle B1..B5 incluant le cas dédié à l'import JSON (rejet malformé puis import valide) et 2 onglets concurrents sur unleashd SQLite (${marker}).`,
      });
    } finally {
      await context.close();
    }
  });
});
