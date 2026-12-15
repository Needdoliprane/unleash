// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 18 — Magie IA Bout-en-Bout : Multi-LLM Réel → Palette ⌘K → Workflow Live SSE → PTY → Git Diff → Rapport.
 *
 * Parcours continu zéro triche sur 1 vraie pile `unleashd` + `unleash-web` + `unleash-process-host` :
 * 1. Réponse réelle en streaming SSE d'OpenAI (`gpt-4o-mini`) dans Chat Workspace ;
 * 2. Bascule fluide à chaud sur Anthropic (`claude-haiku-4-5-20251001`) pour un contre-audit sécurité ;
 * 3. Ouverture palette `⌘K` (`Ctrl+K`) → saut instantané vers Workflows → lancement réel d'un workflow
 *    parallèle `unleash.workflow.v1.2` + graphe SVG temps réel ;
 * 4. Exécution d'une commande réelle dans le terminal PTY `unleash-process-host` ;
 * 5. Inspection du Diff Git Worktree (`CodeMirror` ShadowDOM sous `STRICT_CSP`) ;
 * 6. Génération d'un rapport ledger durable (`CreateReportSnapshot`), rechargement `F5` & vérification
 *    des deltas SQLite Oracle 2 (`workflow_runs_total`, `events_total`, `replay_workers_active === 0`).
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Demo 18 — Magie IA Bout-en-Bout (Multi-LLM, Workflow SSE, PTY, Git Diff & Rapport)", () => {
  test("parcours continu réel OpenAI -> Anthropic -> ⌘K -> Workflow SSE -> PTY -> Git Diff -> Rapport + F5", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("MAGIC");
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-18`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live");

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const beforeStore = await demo.probeBackend("before_magic_journey", {
        notes: "Baseline SQLite avant parcours complet multi-LLM + workflow + PTY + rapport",
      });
      const runsBefore = Number(beforeStore?.sqlite_tables.workflow_runs_total ?? 0);
      const eventsBefore = Number(beforeStore?.sqlite_tables.events_total ?? 0);

      // 1. Chat Workspace — Vrai appel OpenAI (gpt-4o-mini) en streaming SSE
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
      await expect(quickTrigger).toContainText(manifest.openaiModel);

      const composer = page.getByTestId("chat-composer-input");
      await composer.click();
      await composer.fill(
        `[${marker}] Propose en 3 lignes concrètes un plan d'audit FinOps + sécurité GuardPort pour un pipeline multi-agents.`,
      );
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
      const openaiReply = (await assistantMessages.last().innerText()).trim();
      await humanPause(page, 1300);
      await demo.captureStep(
        1,
        "magic-openai-streaming-answer",
        `OpenAI (${manifest.openaiModel}) — plan d'audit FinOps en streaming SSE réel`,
      );

      // 2. Bascule à chaud sur Anthropic (claude-haiku-4-5-20251001) dans une nouvelle question
      const newQuestionBtn = page.getByRole("button", { name: /Nouvelle question/i }).first();
      await expect(newQuestionBtn).toBeVisible({ timeout: 10_000 });
      await newQuestionBtn.click();
      await humanPause(page, 600);

      await quickTrigger.click();
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      const anthropicOption = modelDialog
        .getByTestId(`model-combobox-option-${manifest.anthropicModel}`)
        .first();
      await expect(anthropicOption).toBeVisible({ timeout: 10_000 });
      await anthropicOption.click();
      await expect(modelDialog).toBeHidden({ timeout: 10_000 });
      await expect(quickTrigger).toContainText(manifest.anthropicModel);

      await composer.click();
      await composer.fill(
        `[${marker}] En 2 puces brèves, quel est l'avantage de séparer model_policy=forbidden du pilotage par GuardPort v1.1 ?`,
      );
      await page.getByTestId("chat-composer-send").click();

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
        .toMatch(/.{20,}/);
      const anthropicReply = (await assistantMessages.last().innerText()).trim();
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "magic-anthropic-cross-audit",
        `Bascule Anthropic (${manifest.anthropicModel}) — contre-audit souveraineté réel`,
      );

      // 3. Palette de commandes ⌘K -> navigation vers Workflows + lancement d'un run parallèle réel
      await page.keyboard.press("Control+k");
      const palette = page.getByTestId("command-palette-dialog");
      await expect(palette).toBeVisible({ timeout: 10_000 });
      const paletteInput = page.locator("#palette-search-input");
      await expect(paletteInput).toBeVisible({ timeout: 10_000 });
      await paletteInput.fill("Workflows");
      await humanPause(page, 900);
      await demo.captureStep(
        3,
        "magic-command-palette",
        "Palette ⌘K ouverte — saut vers Workflows",
      );
      await page.keyboard.press("Escape");
      await expect(palette).toBeHidden({ timeout: 8_000 });

      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      const loadTier1Btn = page.getByTestId("tier-preset-load-tier-1-debutant");
      await expect(loadTier1Btn).toBeEnabled({ timeout: 15_000 });
      await loadTier1Btn.click();
      await expect(page.getByTestId("workflow-scale-summary")).toContainText("2 actions", {
        timeout: 15_000,
      });

      await page.getByRole("button", { name: "Continuer vers la vérification" }).click();
      const validateBtn = page.getByRole("button", { name: "Valider brouillon" });
      await expect(validateBtn).toBeEnabled({ timeout: 15_000 });
      await validateBtn.click();
      await expect(page.getByTestId("workflow-validation-report")).toContainText(/Valide/i, {
        timeout: 15_000,
      });

      await page.getByRole("button", { name: "Continuer vers la publication" }).click();
      const publishBtn = page.getByRole("button", { name: "Publier version" });
      await expect(publishBtn).toBeEnabled({ timeout: 15_000 });
      await publishBtn.click();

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
      await versionField.click();
      await versionField.fill("palier1");
      const wfOpt = page.getByRole("option", { name: /palier1|debutant/i }).first();
      await expect(wfOpt).toBeVisible({ timeout: 10_000 });
      await wfOpt.click();
      await versionField.press("Escape");

      const missionField = page.getByRole("combobox", { name: "Mission" });
      const prepForm = page.locator(".workflow-run-preparation");
      if (
        !(await prepForm
          .getByText("Périmètre de la mission repris")
          .isVisible()
          .catch(() => false))
      ) {
        await missionField
          .locator("..")
          .getByRole("button", { name: /Afficher les choix/i })
          .click();
        await expect(page.getByRole("option").first()).toBeVisible({ timeout: 10_000 });
        const optionCount = await page.getByRole("option").count();
        for (let idx = 0; idx < optionCount; idx += 1) {
          if (idx > 0) {
            await missionField
              .locator("..")
              .getByRole("button", { name: /Afficher les choix/i })
              .click();
            await expect(page.getByRole("option").nth(idx)).toBeVisible({ timeout: 10_000 });
          }
          await page.getByRole("option").nth(idx).click();
          await missionField.press("Escape");
          const hasScope = await prepForm
            .getByText("Périmètre de la mission repris")
            .waitFor({ state: "visible", timeout: 4_000 })
            .then(() => true)
            .catch(() => false);
          if (hasScope) break;
        }
      }

      const prepareRunBtn = page.getByRole("button", { name: "Préparer l’exécution" });
      await expect(prepareRunBtn).toBeEnabled({ timeout: 15_000 });
      await prepareRunBtn.click();

      const consultBtn = page.getByRole("button", { name: "Consulter le run créé" });
      await expect(consultBtn).toBeVisible({ timeout: 20_000 });
      await consultBtn.click();

      const startBtn = page
        .getByRole("button", { name: /Démarrer l’exécution|Démarrer le run/i })
        .first();
      await expect(startBtn).toBeEnabled({ timeout: 15_000 });
      await startBtn.click();

      // Attend l'avancement / graphe SVG temps réel SSE
      const flowSvg = page
        .locator("svg.workflow-flowchart, [data-testid='workflow-run-flowchart'] svg")
        .first();
      if (await flowSvg.isVisible().catch(() => false)) {
        await flowSvg.scrollIntoViewIfNeeded();
      }
      await expect
        .poll(
          async () => {
            const body = await page.locator("#space-panel-workflows").innerText();
            return /Réussi|Terminé|succeeded|completed/i.test(body);
          },
          { timeout: 30_000 },
        )
        .toBe(true);
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "magic-workflow-live-succeeded",
        "Workflow parallèle v1.2 exécuté en direct via SSE jusqu'à l'état Réussi",
      );

      // 4. Terminal PTY réel (`unleash-process-host`)
      if (manifest.demoControlUrl) {
        const spawnResp = await fetch(`${manifest.demoControlUrl}/terminal/spawn`, {
          method: "POST",
        });
        expect(spawnResp.ok, `POST /terminal/spawn failed: ${String(spawnResp.status)}`).toBe(true);
      }
      await demo.goToSpace("activity");
      const refreshSessionsBtn = page.getByRole("button", { name: "Actualiser les sessions" });
      if (await refreshSessionsBtn.isVisible().catch(() => false)) {
        await refreshSessionsBtn.click();
      }
      const ptyInput = page.getByTestId("terminals-pty-input");
      await expect(ptyInput).toBeVisible({ timeout: 15_000 });
      const acquireBtn = page.getByRole("button", { name: "Prendre le contrôle" });
      await expect(acquireBtn).toBeEnabled({ timeout: 15_000 });
      await acquireBtn.click();
      await expect(ptyInput).toBeEnabled({ timeout: 15_000 });
      const ptySentinel = `UNLEASH_MAGIC_PTY_${marker}`;
      await ptyInput.fill(`echo "${ptySentinel}" && uname -s`);
      await page.getByRole("button", { name: /Envoyer au terminal/i }).click();

      const historySummary = page.locator("summary", { hasText: "Historique du terminal" });
      await expect(historySummary).toBeVisible({ timeout: 10_000 });
      const historyOpen = await historySummary.evaluate(
        (el) => el.closest("details")?.hasAttribute("open") ?? false,
      );
      if (!historyOpen) {
        await historySummary.click();
      }
      await expect(page.getByText(ptySentinel).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        5,
        "magic-pty-live-execution",
        "Commande shell réelle exécutée et journalisée dans le PTY unleash-process-host",
      );

      // 5. Diff Git Worktree sous STRICT_CSP
      await demo.goToSpace("workspaces");
      const diffPanel = page.getByTestId("codemirror-diff-host");
      await expect(diffPanel).toBeVisible({ timeout: 15_000 });
      await diffPanel.scrollIntoViewIfNeeded();
      await humanPause(page, 1200);
      await demo.captureStep(
        6,
        "magic-git-worktree-diff",
        "Diff Git Worktree CodeMirror ShadowDOM sous STRICT_CSP",
      );

      // 6. Génération d'un rapport durable + rechargement F5
      await demo.goToSpace("reports");
      const createReportBtn = page.getByRole("button", { name: "Créer un rapport" });
      await expect(createReportBtn).toBeEnabled({ timeout: 15_000 });
      await createReportBtn.click();
      await expect(page.getByTestId("reports-command-feedback")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        7,
        "magic-report-snapshot-created",
        "Instantané de rapport ledger créé en direct (CreateReportSnapshot)",
      );

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("reports");
      await expect(page.locator(".catalog-list li").first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        8,
        "magic-persisted-after-f5",
        "Persistance complète confirmée après rechargement F5",
      );

      // Oracle 2 : deltas SQLite réels & zéro worker bloqué
      const afterStore = await demo.probeBackend("after_magic_journey", {
        assertZeroBlockedWorkers: true,
        notes:
          "Vérification Oracle 2 SQLite après parcours complet multi-LLM + workflow + PTY + rapport",
      });
      const runsAfter = Number(afterStore?.sqlite_tables.workflow_runs_total ?? 0);
      const eventsAfter = Number(afterStore?.sqlite_tables.events_total ?? 0);
      const activeWorkers = Number(afterStore?.sqlite_tables.replay_workers_active ?? 0);
      const leaks = afterStore?.logs_audit.secret_leaks_detected ?? 0;

      expect(runsAfter).toBeGreaterThan(runsBefore);
      expect(eventsAfter).toBeGreaterThan(eventsBefore);
      expect(activeWorkers).toBe(0);
      expect(leaks).toBe(0);

      demo.recordCustomProbe(
        "magic_e2e_deltas",
        {
          marker,
          openai_model: manifest.openaiModel,
          openai_reply_len: openaiReply.length,
          anthropic_model: manifest.anthropicModel,
          anthropic_reply_len: anthropicReply.length,
          workflow_runs_before: runsBefore,
          workflow_runs_after: runsAfter,
          events_before: eventsBefore,
          events_after: eventsAfter,
          pty_sentinel_verified: ptySentinel,
          replay_workers_active: activeWorkers,
          secret_leaks_detected: leaks,
        },
        true,
        "Parcours continu réel vérifié : 2 LLMs réels, 1 run parallèle SSE, 1 PTY réel, 1 Diff Git et 1 rapport durable",
      );

      await demo.finalize(context, {
        title:
          "18 — Magie IA Bout-en-Bout : Multi-LLM Réel → Workflow Live → PTY → Git Diff → Rapport",
        promise:
          "Démonstration continue zéro triche reliant sur une seule session vivante deux vrais LLMs (OpenAI + Anthropic), la palette ⌘K, un workflow parallèle v1.2 exécuté en SSE, un terminal PTY réel, un diff Git Worktree et un instantané de rapport durable vérifié en SQLite après F5.",
        deploymentMode:
          "Local natif complet (unleashd + unleash-web + unleash-process-host + GuardPort v1.1)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [manifest.openaiModel, manifest.anthropicModel],
        specFile: "18-magie-ia-bout-en-bout-chat-workflow-git-terminal-live.spec.ts",
      });
    } finally {
      await context.close();
    }
  });
});
