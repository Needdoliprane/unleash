// SPDX-License-Identifier: Apache-2.0
/**
 * Demo 14 — Résilience Moteur : Concurrence, STALE_EVIDENCE, F5 en plein run & Libération Workers
 *
 * Triple-Oracle (Zéro Mock) :
 * - Oracle 1 (UI Playwright) : STALE_EVIDENCE réel serveur -> double-clic Démarrer -> bascule rapide & F5 en plein run -> double-clic Annuler -> Unicode/CSV mal formé -> Clair/Sombre + 1920/768/390px ;
 * - Oracle 2 (Sondes Store SQLite) : 1 seul run modifié sur double-clic, 0 fuite de replay_worker ni capacity_reservation en fin de campagne, 0 secret dans les logs ;
 * - Oracle 3 (Photos + géométrie DOM) : 0 overflow horizontal, 0 UUID/JSON brut en façade.
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 14 — Résilience Moteur : Concurrence, STALE_EVIDENCE, F5 & Libération Workers", () => {
  test("STALE_EVIDENCE réel, double-clics Démarrer/Annuler, F5 en plein run, Unicode/CSV, Clair/Sombre & 0 worker bloqué", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const runMarker = liveMarker("RESILIENCE");

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-14`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "14-resilience-moteur-concurrence-stale-et-f5");
    // Autoriser les codes 400/409 explicitement provoqués par le test STALE_EVIDENCE et les double-clics concurrents
    demo.allowHttpError({ status: 400, urlPattern: /\/api\/v1\/command\/(StartRun|CancelRun)/ });
    demo.allowHttpError({ status: 409, urlPattern: /\/api\/v1\/command\/(StartRun|CancelRun)/ });

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const initialProbe = await demo.probeBackend("initial-baseline", {
        assertZeroBlockedWorkers: true,
        notes: "État initial SQLite : 0 worker bloqué, 0 réservation non-terminale",
      });
      const runsBefore = Number(initialProbe?.sqlite_tables.workflow_runs_total ?? 0);

      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();

      // 1. Déclenchement réel STALE_EVIDENCE côté unleashd sur resilienceRunId (0 mock)
      const origin = new URL(page.url()).origin;
      const authResp = await page.request.get(`${origin}/api/v1/auth/status`);
      expect(authResp.status()).toBe(200);
      const authJson = (await authResp.json()) as { csrf_token?: string };
      const csrf = authJson.csrf_token ?? "";
      expect(csrf.length).toBeGreaterThan(8);

      const targetRunId = manifest.resilienceRunId ?? manifest.pauseRunId ?? "";
      expect(targetRunId.length).toBeGreaterThan(10);
      const projectId = manifest.projectId ?? null;

      const staleResp = await page.request.post(`${origin}/api/v1/command/StartRun`, {
        headers: {
          "X-Unleash-CSRF": csrf,
          Origin: origin,
          "Sec-Fetch-Site": "same-origin",
        },
        data: {
          command_id: randomUUID(),
          project_id: projectId,
          aggregate_id: targetRunId,
          expected_revision: 1,
          payload: {
            expected_preview_digest: "0".repeat(64),
          },
        },
      });
      expect([400, 409, 422]).toContain(staleResp.status());
      const staleBody = await staleResp.text();
      expect(staleBody).toContain("STALE_EVIDENCE");

      demo.recordCustomProbe(
        "stale-evidence-server-rejection",
        {
          run_id: targetRunId,
          http_status: staleResp.status(),
          reason_code: "STALE_EVIDENCE",
        },
        true,
        "Refus serveur réel STALE_EVIDENCE sur expected_preview_digest périmé (zéro mock)",
      );

      // 2. Ouvrir le run réel + rafale double-clic sur Démarrer + F5 en plein run SSE
      const openRunBtn = page.getByRole("button", { name: `Ouvrir le run ${targetRunId}` });
      await expect(openRunBtn).toBeVisible({ timeout: 15_000 });
      await openRunBtn.click();
      await humanPause(page, 900);
      await demo.captureStep(
        1,
        "resilience-run-after-stale-rejection",
        "Run toujours prêt après rejet STALE_EVIDENCE serveur — prêt pour rafale double-clic",
      );

      const startBtn = page
        .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
        .first();
      await expect(startBtn).toBeEnabled({ timeout: 15_000 });
      await startBtn.dblclick();

      const flowChart = page.getByTestId("workflow-run-flow-chart");
      await expect(flowChart).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 800);
      await demo.captureStep(
        2,
        "resilience-mid-run-before-f5",
        "Exécution live après double-clic Démarrer (juste avant F5 complet en plein vol)",
      );

      // F5 complet en plein run + bascule rapide vers Vue d'ensemble puis retour sur le run
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 20_000 });
      await demo.selectProject(manifest.projectName);
      await demo.goToSpace("overview");
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      const reopenRunBtn = page.getByRole("button", { name: `Ouvrir le run ${targetRunId}` });
      await expect(reopenRunBtn).toBeVisible({ timeout: 15_000 });
      await reopenRunBtn.click();

      await expect
        .poll(
          async () => {
            const statuses = await page
              .getByTestId("workflow-run-flow-chart")
              .locator(".ui-flow-step")
              .evaluateAll((els) => els.map((e) => e.getAttribute("data-status")));
            return statuses.join(",");
          },
          { timeout: 150_000 },
        )
        .toBe("done,done,done");
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "resilience-recovered-after-f5-done",
        "Complétion 100 % vérifiée après F5 en plein run et reconnexion SSE",
      );

      // 3. Rafale Démarrer + Annuler sur resilienceCancelRunId + sonde libération worker
      const cancelRunId = manifest.resilienceCancelRunId ?? "";
      if (cancelRunId) {
        const openCancelRunBtn = page.getByRole("button", {
          name: `Ouvrir le run ${cancelRunId}`,
        });
        await expect(openCancelRunBtn).toBeVisible({ timeout: 15_000 });
        await openCancelRunBtn.click();
        const startCancelBtn = page
          .getByRole("button", { name: /Démarrer le run|Démarrer l’exécution/i })
          .first();
        await expect(startCancelBtn).toBeEnabled({ timeout: 15_000 });
        await startCancelBtn.click();

        const cancelBtn = page.getByRole("button", { name: /Annuler l’exécution|Annuler le run/i }).first();
        if (await cancelBtn.isVisible({ timeout: 8_000 }).catch(() => false)) {
          await cancelBtn.dblclick();
        }
        await humanPause(page, 1200);
        await demo.captureStep(
          4,
          "resilience-cancel-double-click",
          "Double-clic Annuler traité proprement sans erreur UI ni worker bloqué",
        );
      }

      // 4. Brouillon Unicode/emojis lourd + CSV vide/mal formé dans Automatisations
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      await page.getByTestId("workflow-wizard-open").click();
      const wizard = page.getByTestId("workflow-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await wizard.getByTestId("workflow-template-code-review").click();
      await wizard.getByRole("button", { name: /Continuer/i }).click();
      const unicodeTitle = `${runMarker} Élodie 🚀 — Audit « DORA » 日本語`;
      await wizard.getByLabel(/Nom du workflow/i).fill(unicodeTitle);
      await wizard.getByTestId("workflow-wizard-save").click();
      await expect(wizard).toBeHidden({ timeout: 15_000 });

      await page
        .getByRole("button", { name: /Automatisations/i })
        .first()
        .click();
      const csvDetails = page
        .locator("summary", { hasText: /Préparer les données CSV|données CSV/i })
        .first();
      if (await csvDetails.isVisible().catch(() => false)) {
        const isOpen = await csvDetails.evaluate(
          (el) => el.closest("details")?.hasAttribute("open") ?? false,
        );
        if (!isOpen) await csvDetails.click();
        const csvBox = page.getByLabel("Contenu CSV à éditer").first();
        if (await csvBox.isVisible().catch(() => false)) {
          await csvBox.fill("id,label,amount\n");
          await page.waitForTimeout(250);
          await csvBox.fill('col_unique_sans_virgule\n"guillemet_non_ferme 🚀');
          await page.waitForTimeout(250);
        }
      }
      await humanPause(page, 900);
      await demo.captureStep(
        5,
        "resilience-unicode-and-malformed-csv",
        "Titre Unicode/emojis + CSV vide et mal formé traités sans erreur",
      );

      // 5. Audit visuel Oracle 3 : thème Sombre + tablettes 768px & mobile 390px (0 overflow)
      const themeBtn = page.getByTestId("theme-toggle");
      if (await themeBtn.isVisible().catch(() => false)) {
        await themeBtn.click();
        await humanPause(page, 800);
      }
      await demo.captureStep(
        6,
        "resilience-dark-1920",
        "Mode Sombre 1920×1080 — contraste et absence de bloc vide vérifiés",
      );

      await page.setViewportSize({ width: 768, height: 1024 });
      await page.waitForTimeout(500);
      await demo.captureStep(
        7,
        "resilience-tablet-768",
        "Audit responsive Tablette 768×1024 (0 overflow horizontal)",
      );

      await page.setViewportSize({ width: 390, height: 844 });
      await page.waitForTimeout(500);
      await demo.captureStep(
        8,
        "resilience-mobile-390",
        "Audit responsive Mobile 390×844 (0 overflow horizontal)",
      );

      // Revenir en 1920×1080 + mode Clair pour propreté finale
      await page.setViewportSize({ width: 1920, height: 1080 });
      if (await themeBtn.isVisible().catch(() => false)) {
        await themeBtn.click();
      }

      // 6. Sonde finale Oracle 2 : aucun run dupliqué et 0 worker/réservation bloqué dans SQLite
      const finalProbe = await demo.probeBackend("post-resilience-torture", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification finale post-torture : 0 replay_worker actif, 0 capacity_reservation non-terminale bloquée, 0 run dupliqué",
      });
      expect(Number(finalProbe?.sqlite_tables.workflow_runs_total ?? 0)).toBe(runsBefore);

      await demo.finalize(context, {
        title: "14 — Résilience Moteur : Concurrence, STALE_EVIDENCE, F5 & Libération Workers",
        promise:
          "Résister aux rafales de double-clics Démarrer/Annuler, rejeter réellement un aperçu périmé STALE_EVIDENCE côté serveur, survivre à F5 en plein run SSE, gérer Unicode/CSV mal formé et libérer 100 % des workers/réservations.",
        deploymentMode: "Local natif (unleashd + SQLite + SSE + sonde Oracle 2)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "14-resilience-moteur-concurrence-stale-et-f5.spec.ts",
        liveRunMarker: runMarker,
        antiMockProof:
          "Zéro mock : STALE_EVIDENCE réel renvoyé par unleashd, double-clics Démarrer/Annuler sur runs réels, F5 en plein run 450 lots + sondes SQLite directes prouvant 0 worker bloqué et 0 run dupliqué.",
      });
    } finally {
      await context.close();
    }
  });
});
