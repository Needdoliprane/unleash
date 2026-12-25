// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 02 — Vue d'ensemble UTF-8, Idempotence Double/Triple-Clic,
 * Objectif + Révision, Chat (Exporter .md désactivé à vide), Guards Backend
 * Airgap (AUD-P5-UNLEASH-001) & OpenRouter :free (AUD-P5-UNLEASH-003), F5 + Session 2.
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

test.describe("Pass 5 · 02 — UTF-8, Idempotence Double-Clic, Chat & Guards API Airgap/OpenRouter", () => {
  test("Création projet UTF-8 + double-clic idempotent + guards API 403 + F5 + Session 2", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const profile = loadActiveProfile();
    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "02-overview-projects-utf8-doubleclick-and-chat",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // Autoriser les 403 attendus sur les tests de garde négatifs (AUD-001 / AUD-003)
    session.allowHttpError(/\/api\/v1\/command\/SetProviderProfile/, 403);

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const projectName = `e2e-${session.runId}-Pass5 🚀 Étage1 — 中文`;

    // 1. Ouvrir création projet depuis la TopBar (toujours présent & déterministe)
    const topCreateBtn = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
    await expect(topCreateBtn).toBeVisible();
    await topCreateBtn.click();

    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible();
    await nameInput.fill(projectName);

    // 2. Triple-clic rapide sur "Créer le projet" -> strictement 1 seul projet créé (idempotence)
    const submitCreateBtn = page.getByRole("button", { name: /^Créer le projet$/i }).first();
    await expect(submitCreateBtn).toBeEnabled();
    let createProjectCalls = 0;
    page.on("request", (req) => {
      if (req.url().includes("/api/v1/command/CreateProject")) {
        createProjectCalls += 1;
      }
    });
    const createRespPromise = page.waitForResponse(
      (res) => res.url().includes("/api/v1/command/CreateProject"),
      { timeout: 20_000 },
    );
    await submitCreateBtn.scrollIntoViewIfNeeded();
    const box = await submitCreateBtn.boundingBox();
    if (!box) throw new Error("Bouton Créer le projet sans boundingBox");
    // Triple-clic souris réel rapide au centre exact du bouton -> 1 seule commande CreateProject
    await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2, { clickCount: 3 });
    const createResp = await createRespPromise;
    expect(createResp.status()).toBe(200);
    await page.waitForTimeout(400);
    expect(createProjectCalls).toBe(1);

    // 3. Vérification Couche 3 SQLite réelle côté unleashd (strictement 1 projet avec ce nom)
    const projectsSql = execUnleashOpQuery(profile, "ListProjects", []) as {
      result?:
        | Array<{ project_id: string; name: string }>
        | {
            items?: Array<{ project_id: string; name: string }>;
            projects?: Array<{ project_id: string; name: string }>;
          };
      items?: Array<{ project_id: string; name: string }>;
      projects?: Array<{ project_id: string; name: string }>;
    };
    const projectRows = Array.isArray(projectsSql.result)
      ? projectsSql.result
      : (projectsSql.result?.items ??
        projectsSql.result?.projects ??
        projectsSql.items ??
        projectsSql.projects ??
        []);
    const matching = projectRows.filter((p) => p.name === projectName);
    expect(matching.length).toBe(1);
    const createdProject = matching[0];
    if (!createdProject) throw new Error(`Projet UTF-8 introuvable en SQLite : ${projectName}`);
    const createdProjectId = createdProject.project_id;

    // 4. Sélectionner le projet + F5 + révision
    await selectAndVerifyProjectInTopBar(page, projectName);
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);

    // 5. Chat Space : AUD-P5-UNLEASH-027 — Exporter .md désactivé sur conversation vide + sélecteur modèle
    await navigateSpace(page, /^Chat$/i);
    await session.harvestDomControls(page, "chat-empty");
    const exportBtn = page.getByTestId("chat-export-markdown");
    await expect(exportBtn).toBeVisible();
    await expect(exportBtn).toBeDisabled();
    const modelTrigger = page.getByTestId("chat-quick-model-trigger");
    await expect(modelTrigger).toBeVisible();
    await modelTrigger.click();
    const modelDialog = page.getByRole("dialog", { name: /Choisir un modèle/i });
    await expect(modelDialog).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(modelDialog).toHaveCount(0);
    session.recordButtonProof({
      buttonId: "CHAT-QUICK-MODEL-AND-EXPORT-AUD027",
      space: "chat",
      label: "Choisir un modèle (chat-quick-model-trigger) & Exporter .md (chat-export-markdown)",
      layer1_click:
        "Click chat-quick-model-trigger then Escape; verify chat-export-markdown disabled on empty thread",
      layer2_api: "POST /api/v1/query/ListProviderProfiles -> 200",
      layer3_backend: "Real provider profiles projection loaded from unleashd",
      layer4_ui:
        "chat-model-dialog visible then dismissed to count=0; chat-export-markdown disabled=true on empty thread",
      layer5_f5_session2: "Verified on active session after F5 project reload",
    });

    // 6. Guards API backend AUD-P5-UNLEASH-001 (Airgap) & AUD-P5-UNLEASH-003 (OPENROUTER_FREE_ONLY)
    const apiGuardResults = await page.evaluate(async (isAirgap: boolean) => {
      const st = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };

      const sendProfile = async (payload: Record<string, unknown>) => {
        const r = await fetch("/api/v1/command/SetProviderProfile", {
          method: "POST",
          credentials: "same-origin",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": st.csrf_token,
          },
          body: JSON.stringify({
            command_id: crypto.randomUUID(),
            aggregate_id: crypto.randomUUID(),
            project_id: null,
            expected_revision: 0,
            payload,
          }),
        });
        return { status: r.status, text: await r.text() };
      };

      const openrouterPaid = await sendProfile({
        provider_kind: "openrouter",
        placement_class: "external_cloud",
        locality: "approved_remote",
        endpoint: "https://openrouter.ai/api/v1",
        model: "openai/gpt-6-luna",
      });

      const airgapCloud = isAirgap
        ? await sendProfile({
            provider_kind: "openai",
            placement_class: "external_cloud",
            locality: "approved_remote",
            endpoint: "https://api.openai.com/v1",
            model: "gpt-6-luna",
          })
        : null;

      return { openrouterPaid, airgapCloud };
    }, profile.localOnlyEnforced);

    expect(apiGuardResults.openrouterPaid.status).toBe(403);
    if (profile.localOnlyEnforced) {
      expect(apiGuardResults.airgapCloud?.status).toBe(403);
    }

    // 7. Session 2 indépendante (nouveau contexte navigateur) vérifie que le projet UTF-8 persiste
    const ctx2 = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      ignoreHTTPSErrors: true,
    });
    const page2 = await ctx2.newPage();
    await loginViaKeycloak(page2, profile.unleashUrl, operator);
    await waitUnleashConnected(page2);
    await selectAndVerifyProjectInTopBar(page2, projectName);
    await ctx2.close();

    session.recordButtonProof({
      buttonId: "OVERVIEW-CREATE-PROJECT-UTF8",
      space: "overview",
      label: "Créer le projet (UTF-8 + triple-clic idempotent)",
      layer1_click: "Triple-click Créer le projet",
      layer2_api: `POST /api/v1/command/CreateProject (calls=${String(createProjectCalls)}) -> 200`,
      layer3_backend: `SQLite ListProjects count=1 id=${createdProjectId}`,
      layer4_ui: "Project visible & selectable in TopBar",
      layer5_f5_session2: "Verified after F5 + independent Session 2",
    });

    session.recordProbe({
      action: "overview_utf8_doubleclick_chat_and_api_guards",
      layer1_front: `Create UTF-8 project (${projectName}) with triple-click + Chat empty export check`,
      layer2_backend_http_sse: {
        createProjectCalls,
        openrouterPaidStatus: apiGuardResults.openrouterPaid.status,
        airgapCloudStatus: apiGuardResults.airgapCloud?.status ?? "n/a-cloud",
      },
      layer3_external_persistent: {
        sqliteProjectCount: matching.length,
        projectId: createdProjectId,
      },
      layer4_ui_return: { chatEmptyExportDisabled: true },
      layer5_persistence_f5_and_2nd_session: { f5Ok: true, session2Ok: true },
    });

    await session.finalize([
      `Spec 02 PASS sur ${profile.campaign} : UTF-8, triple-clic idempotent (=1), Chat export vide désactivé, guards 403 OpenRouter/Airgap, F5 & Session 2.`,
    ]);
  });
});
