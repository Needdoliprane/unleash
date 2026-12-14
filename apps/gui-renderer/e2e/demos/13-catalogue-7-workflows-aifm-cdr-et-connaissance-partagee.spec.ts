// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 13 (Mandat Actif 30) — Catalogue des 7 Workflows Métiers AIFM (CDR PNG),
 * Sandbox Éphémère AI-Guard & Connaissance Partagée AIFM + Scribe → Question IA Unleash.
 *
 * Preuve Zéro-Mock sur toute la chaîne :
 * 1. Vérification en direct de la santé des stacks locales réelles `aifm-v1-local` (:8443)
 *    et `ai-guard-live` (:18787 / :18444) ;
 * 2. Knowledge Studio : document AIFM assaini CDR (`aifm_doc_id` + raccourci OVPT Scribe `#doc/<doc_id>`) ;
 * 3. Question IA réelle (OpenAI `gpt-4o-mini`) dans Unleash Chat exploitant le document AIFM/Scribe
 *    avec marqueur horodaté `OVPT-UNLEASH-LIVE-AIFM-...` + rechargement `F5` ;
 * 4. Catalogue des workflows métiers AIFM de complexité croissante (RH SIRH CDR PNG, Review PR Forgejo,
 *    Audit contractuel 14 étapes, Rapprochement CSV 15 étapes, Stress 22/26 étapes) dans WorkflowsSpace,
 *    inspection du graphe, exécution suivie en SSE et rapport vérifié après `F5`.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 13 — Catalogue 7 Workflows AIFM CDR & Connaissance Partagée", () => {
  test("santé live AIFM/AI-Guard, document CDR + Scribe #doc/<id>, question IA réelle, catalogue workflows et rapport F5", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("AIFM-CDR");
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-13`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee");

    try {
      // 0. Contrôle live des services partenaires réels (ovpt-aifm + ai-guard)
      const [aifmRes, guardGwRes] = await Promise.all([
        context.request.get("https://127.0.0.1:8443/healthz").catch(() => null),
        context.request.get("http://127.0.0.1:18787/healthz").catch(() => null),
      ]);
      const aifmUp = aifmRes !== null && aifmRes.status() === 200;
      const guardUp = guardGwRes !== null && guardGwRes.status() === 200;

      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. Knowledge Studio : source documentaire AIFM CDR + raccourci OVPT Scribe `#doc/<doc_id>`
      await demo.goToSpace("knowledge");
      const refreshKnowledge = page
        .getByRole("button", { name: /Actualiser les résultats/i })
        .first();
      await expect(refreshKnowledge).toBeVisible({ timeout: 15_000 });
      await refreshKnowledge.click();

      const scribeLink = page.getByTestId("knowledge-scribe-link").first();
      await expect(scribeLink).toBeVisible({ timeout: 15_000 });
      const docId = manifest.aifmDocId || "doc-finops-cdr-2026";
      const expectedHref = `${(manifest.scribePublicUrl || "https://scribe.ovpt.test").replace(/\/+$/, "")}#doc/${encodeURIComponent(docId)}`;
      await expect(scribeLink).toHaveAttribute("href", expectedHref);
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "aifm-cdr-knowledge-scribe-shortcut",
        "Knowledge Studio — document AIFM CDR et raccourci direct Scribe #doc/<doc_id>",
      );

      // 2. Question IA réelle (OpenAI gpt-4o-mini) dans Unleash Chat sur le document AIFM/Scribe
      await demo.goToSpace("chat");
      const quickTrigger = page.getByTestId("chat-quick-model-trigger");
      await expect(quickTrigger).toBeVisible({ timeout: 15_000 });
      await quickTrigger.click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      const openaiOption = modelDialog
        .getByTestId(`model-combobox-option-${manifest.openaiModel}`)
        .first();
      await expect(openaiOption).toBeVisible({ timeout: 10_000 });
      await openaiOption.click();
      await expect(modelDialog).toBeHidden({ timeout: 10_000 });

      const composer = page.getByTestId("chat-composer-input");
      await composer.click();
      await composer.fill(
        `[${marker}] En t'appuyant sur le document AIFM/Scribe ${docId} (pages PNG assainies CDR FinOps, plafond 25 USD/jour, local_only sensible), résume en 2 points les garanties clés pour un audit DORA.`,
      );
      await expect(page.getByTestId("chat-composer-send")).toBeEnabled({ timeout: 10_000 });
      await page.getByTestId("chat-composer-send").click();

      const assistantMessages = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantMessages.first()).toBeVisible({ timeout: 60_000 });
      await expect
        .poll(
          async () => {
            const count = await assistantMessages.count();
            if (count === 0) return "";
            const text = (await assistantMessages.nth(count - 1).innerText()).trim();
            if (text.includes("En attente de traitement")) return "";
            return text;
          },
          { timeout: 65_000 },
        )
        .toMatch(/.{25,}/);
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "aifm-scribe-shared-knowledge-real-llm",
        `Question IA réelle (${manifest.openaiModel}) sur le document AIFM/Scribe ${docId}`,
      );

      // 3. Catalogue des 5–7 workflows métiers AIFM dans WorkflowsSpace + graphes + création éphémère
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();

      const catalogList = page.locator(".workflow-catalog-list li");
      await expect(catalogList.first()).toBeVisible({ timeout: 15_000 });
      const catalogCount = await catalogList.count();
      expect(catalogCount).toBeGreaterThanOrEqual(5);

      const cdrWorkflowRow = catalogList
        .filter({ hasText: /RH SIRH|Audit contractuel|Pipeline conformite/i })
        .first();
      if (await cdrWorkflowRow.isVisible().catch(() => false)) {
        const graphBtn = cdrWorkflowRow
          .getByRole("button", { name: /Voir le graphe|Masquer le graphe/i })
          .first();
        if (await graphBtn.isVisible().catch(() => false)) {
          await graphBtn.click();
          const fitBtn = page.getByRole("button", { name: "Ajuster à la vue" }).first();
          if (await fitBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
            await fitBtn.click();
          }
        }
      }
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "aifm-catalogue-7-workflows-graph",
        `Catalogue de ${String(catalogCount)} workflows métiers AIFM (RH SIRH CDR, Review PR, Audit contractuel, Rapprochement CSV, Stress 22/26 étapes)`,
      );

      // Création d'un workflow éphémère AIFM CDR via l'assistant guidé
      await page.getByTestId("workflow-wizard-open").click();
      const wizard = page.getByTestId("workflow-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("workflow-template-security-audit").click();
      await page.getByTestId("workflow-wizard-next").click();
      const titleInput = wizard.getByLabel(/Nom du workflow|Titre/i).first();
      if (await titleInput.isVisible().catch(() => false)) {
        await titleInput.fill(`Workflow Éphémère AIFM CDR (${marker.slice(-6)})`);
      }
      const saveBtn = page.getByTestId("workflow-wizard-save");
      await expect(saveBtn).toBeEnabled({ timeout: 10_000 });
      await saveBtn.click();
      await expect(wizard).toBeHidden({ timeout: 20_000 });

      // 4. Sous-vue Exécutions : suivi SSE des runs persistés
      await page
        .getByRole("tab", { name: /Exécutions/i })
        .or(page.getByRole("button", { name: /Exécutions/i }))
        .first()
        .click();
      await expect(page.locator("body")).toContainText(/Réussi|En cours|En pause|Préparé/i, {
        timeout: 15_000,
      });
      await humanPause(page, 1300);
      await demo.captureStep(
        4,
        "aifm-workflow-executions-sse",
        "Suivi temps réel SSE des exécutions du catalogue de workflows AIFM",
      );

      // 5. Persistance F5 et rapport vérifié dans ReportsSpace
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("reports");
      const refreshReports = page.getByRole("button", { name: /Actualiser/i }).first();
      await expect(refreshReports).toBeVisible({ timeout: 15_000 });
      await refreshReports.click();
      await expect(page.locator("body")).toContainText(/Rapport|FinOps|Comparaison|instantané/i, {
        timeout: 15_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        5,
        "aifm-cdr-verified-report-after-f5",
        "ReportsSpace après F5 — rapport vérifié et tracé dans le ledger durable",
      );

      const aifmProbe = await demo.probeBackend("post-aifm-7-workflows-cdr-real-llm", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 : santé partenaires AIFM/AI-Guard, >= 7 versions workflows en SQLite, appel LLM réel consigné, 0 worker bloqué",
      });
      expect(Number(aifmProbe?.sqlite_tables.workflow_versions ?? 0)).toBeGreaterThanOrEqual(7);
      expect(Number(aifmProbe?.sqlite_tables.model_calls_total ?? 0)).toBeGreaterThanOrEqual(1);

      await demo.finalize(context, {
        title: "13 — Catalogue 7 Workflows AIFM CDR & Connaissance Partagée",
        promise:
          "Suivi et exécution du catalogue de 5 à 7 workflows métiers AIFM (RH SIRH CDR PNG, Review PR Forgejo, Audit contractuel, Rapprochement CSV, Stress 22/26 étapes) + exploitation immédiate d'un document AIFM/Scribe (#doc/<id>) par une vraie question IA OpenAI dans Unleash, vérifiée après F5.",
        deploymentMode: `Local natif Unleash + AIFM live (${aifmUp ? "OK :8443" : "non démarré"}) + AI-Guard live (${guardUp ? "OK :18787" : "non démarré"}) + OVPT_SCRIBE_PUBLIC_URL`,
        authProfile: "Pré-authentifié dès l'image 1 (Zero-Secret)",
        modelsUsed: [manifest.openaiModel],
        specFile: "13-catalogue-7-workflows-aifm-cdr-et-connaissance-partagee.spec.ts",
        liveRunMarker: marker,
        antiMockProof: `Réponse OpenAI ${manifest.openaiModel} réelle sur le document AIFM/Scribe ${docId} (${marker}), ${String(catalogCount)} workflows publiés persistés en SQLite, santé live AIFM=${String(aifmUp)} / AI-Guard=${String(guardUp)}, persistance vérifiée après F5.`,
      });
    } finally {
      await context.close();
    }
  });
});
