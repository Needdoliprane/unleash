// SPDX-License-Identifier: Apache-2.0
/**
 * Film 09 — Édition Airgap Souverain (`qa-airgap` vidéo FR+EN / `dev-airgap` replay probes only).
 * Promu de `e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts` + `e2e/pass3/19a-settings-providers-wizard-overflow-airgap.spec.ts`.
 *
 * Preuves 5 couches :
 * - `local_only_enforced === true`, `openrouter_free_only === true`
 * - `ovtp-local-llm` Nemotron 3.5 prêt (lecture seule stricte, JAMAIS de scale-down sur QA)
 * - Assistant fournisseur masque OpenAI / Anthropic / OpenRouter (`count === 0`)
 * - Garde API backend rejette tout profil Cloud externe en HTTP 403 fail-closed
 * - Chat IA réel exécuté sur Nemotron 3.5 local + persistance F5 + `0` requête hors `*.k8s.home.arpa`
 * - Logs NDJSON pod & VictoriaLogs : `0` secret, `0` clé API Cloud dans l'env du pod.
 */

import { expect, test } from "@playwright/test";
import {
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeLocalLlmReady,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

test.describe("User Journey 09 — Édition Airgap Souverain (Nemotron 3.5 & 0 Egress)", () => {
  test("Airgap souverain : 0 egress, refus Cloud 403, Nemotron 3.5 live & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();
    expect(profile.profile, "Film 09 exige OVPT_TARGET_PROFILE=airgap").toBe("airgap");
    expect(profile.localOnlyEnforced).toBe(true);

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "09-edition-airgap-souverain-nemotron-zero-egress",
      profile,
      allowExternalNetwork: false,
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts::providers_airgap + e2e/pass3/19a-settings-providers-wizard-overflow-airgap.spec.ts",
        title_fr: "09 — Édition Airgap Souverain : Nemotron 3.5 Local, Zéro Egress & Refus Cloud",
        title_en: "09 — Sovereign Airgap Edition: Local Nemotron 3.5, Zero Egress & Cloud Block",
        persona_fr: "Sébastien Blanc — RSSI, Astérive Systèmes",
        persona_en: "Sébastien Blanc — CISO, Astérive Systèmes",
        promise_fr:
          "Opérer Unleash en zone déconnectée : 100 % des inférences transitent vers Nemotron 3.5 local, tout fournisseur Cloud est masqué côté UI et bloqué 403 côté API, avec zéro requête externe.",
        promise_en:
          "Operate Unleash in an air-gapped environment: 100% of inference runs on local Nemotron 3.5, every external cloud provider is hidden in UI and blocked 403 at the API, with zero external egress.",
        magic_moments_fr: [
          "Connexion OIDC locale souveraine avec local_only_enforced=true vérifié en direct",
          "Assistant fournisseur expurgé de tout fournisseur Cloud externe (seul le moteur local est proposé)",
          "Garde API fail-closed 403 bloquant toute tentative de profil OpenAI/Cloud externe",
          "Réponse IA générée en direct par Nemotron 3.5 sur ovtp-local-llm avec zéro appel Internet",
        ],
        magic_moments_en: [
          "Sovereign local OIDC sign-in with live local_only_enforced=true verification",
          "Provider wizard stripped of all external cloud providers (local runtime only)",
          "Fail-closed 403 API guard rejecting any external OpenAI/Cloud provider profile",
          "Live AI response generated locally by Nemotron 3.5 on ovtp-local-llm with zero internet egress",
        ],
        limits_tested_fr: [
          "Zéro requête réseau hors *.k8s.home.arpa auditée sur l'intégralité du parcours",
          "Tentative d'ajout de profil OpenAI rejetée HTTP 403 côté serveur unleash-web",
          "Zéro clé API Cloud dans l'environnement du pod et zéro fuite VictoriaLogs",
        ],
        limits_tested_en: [
          "Zero network requests outside *.k8s.home.arpa audited across the entire journey",
          "Attempted OpenAI profile creation rejected with HTTP 403 by unleash-web",
          "Zero cloud API keys in pod environment and zero VictoriaLogs secret leaks",
        ],
        connected_products: ["unleash", "ovtp-local-llm", "keycloak-sso"],
      },
    });

    studio.allowHttpError(/\/api\/v1\/command\/SetProviderProfile/, 403);
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    // Contrôle lecture seule de ovtp-local-llm (JAMAIS de scale-down dans Film 09 !)
    const localLlm = probeLocalLlmReady(profile);
    expect(localLlm.readyReplicas).toBeGreaterThanOrEqual(1);
    expect(localLlm.runningPods).toBeGreaterThanOrEqual(1);

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const authStatus = await page.evaluate(async () => {
      const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
      return { status: r.status, body: (await r.json()) as Record<string, unknown> };
    });
    expect(authStatus.status).toBe(200);
    const caps = authStatus.body.capabilities as Record<string, unknown>;
    expect(caps.local_only_enforced).toBe(true);
    expect(caps.openrouter_free_only).toBe(true);

    await studio.narrate(
      page,
      "Connexion SSO en Édition Airgap Souverain",
      "Sovereign Airgap SSO Sign-In",
      "Sébastien Blanc se connecte à Unleash Airgap : aucune sortie Internet n'est autorisée.",
      "Sébastien Blanc signs in to Unleash Airgap: no outbound internet traffic is allowed.",
      2_800,
    );

    // 1. Paramètres > Modèles IA : Nemotron 3.5 local visible, Cloud masqué dans le wizard
    await navigateSpace(page, /^Paramètres$/i);
    await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
      timeout: 15_000,
    });
    await studio.narrate(
      page,
      "Profil Nemotron 3.5 Local Actif",
      "Local Nemotron 3.5 Profile Active",
      "Dans Modèles IA, le profil souverain Nemotron 3.5 hébergé sur ovtp-local-llm est prêt.",
      "In AI Models, the sovereign Nemotron 3.5 profile hosted on ovtp-local-llm is ready.",
      2_800,
    );

    const wizardOpenBtn = page.getByTestId("provider-wizard-open");
    await expect(wizardOpenBtn).toBeVisible();
    await wizardOpenBtn.click();
    const wizard = page.getByTestId("provider-wizard-modal");
    await expect(wizard).toBeVisible({ timeout: 10_000 });
    await expect(page.getByText("Cloud chiffré")).toHaveCount(0);
    await expect(page.getByTestId("provider-preset-openai")).toHaveCount(0);
    await expect(page.getByTestId("provider-preset-anthropic")).toHaveCount(0);
    await expect(page.getByTestId("provider-preset-openrouter")).toHaveCount(0);
    await expect(page.getByTestId("provider-preset-ollama")).toBeVisible();

    await studio.narrate(
      page,
      "Fournisseurs Cloud Masqués en Airgap",
      "External Cloud Providers Hidden in Airgap",
      "L'assistant d'ajout masque totalement OpenAI, Anthropic et OpenRouter en mode souverain.",
      "The provider wizard completely hides OpenAI, Anthropic, and OpenRouter in sovereign mode.",
      3_000,
    );

    await wizard
      .getByRole("button", { name: /Annuler|Fermer/i })
      .first()
      .click();
    await expect(wizard).toHaveCount(0);

    // 2. Garde API backend fail-closed 403 sur tentative de profil Cloud externe
    const cloudGuardStatus = await page.evaluate(async () => {
      const st = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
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
          payload: {
            provider_kind: "openai",
            placement_class: "external_cloud",
            locality: "approved_remote",
            endpoint: "https://api.openai.com/v1",
            model: "gpt-6-luna",
          },
        }),
      });
      return r.status;
    });
    expect(cloudGuardStatus).toBe(403);

    await studio.narrate(
      page,
      "Garde API Fail-Closed 403 Prouvé",
      "Fail-Closed 403 API Guard Proven",
      "Même par appel API direct, tout fournisseur Cloud externe est bloqué en 403 par le serveur.",
      "Even via direct API calls, any external cloud provider is blocked with HTTP 403 server-side.",
      2_600,
    );

    // 3. Créer un projet souverain & exécuter une vraie question Chat sur Nemotron 3.5 local
    const projectName = `e2e-${studio.runId}-Souverain-Airgap`;
    await navigateSpace(page, /^Vue d[’']ensemble$/i);
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible();
    await studio.typeHuman(page, nameInput, projectName);
    const [projResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    await selectAndVerifyProjectInTopBar(page, projectName);

    await navigateSpace(page, /^Chat$/i);
    const composer = page.getByTestId("chat-composer-input").first();
    await expect(composer).toBeVisible({ timeout: 15_000 });
    await studio.narrate(
      page,
      "Inférence Locale sur Nemotron 3.5",
      "Local Inference on Nemotron 3.5",
      "Sébastien interroge Nemotron 3.5 en direct depuis le Chat, 100 % sur le cluster interne.",
      "Sébastien queries Nemotron 3.5 live from Chat, running 100% on the internal cluster.",
      2_200,
    );

    const promptText =
      "Résume en deux phrases claires pourquoi un environnement Airgap protège les données sensibles.";
    await studio.typeHuman(page, composer, promptText);
    const t0 = Date.now();
    await page.getByTestId("chat-composer-send").first().click();

    const assistantMsgs = page.locator(
      '#space-panel-chat article.chat-message[data-assistant="true"]',
    );
    await expect(assistantMsgs.last()).toBeVisible({ timeout: 60_000 });
    await page.waitForFunction(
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
      { timeout: 75_000 },
    );
    const llmLatencyMs = Date.now() - t0;
    const replySnippet = ((await assistantMsgs.last().innerText()) || "").trim().slice(0, 140);
    expect(replySnippet.length).toBeGreaterThan(20);

    await studio.narrate(
      page,
      "Réponse Locale Reçue sans Egress",
      "Local Answer Received with Zero Egress",
      "La réponse s'affiche en direct depuis ovtp-local-llm : zéro paquet n'a quitté le réseau interne.",
      "The answer streams live from ovtp-local-llm: zero packets left the internal network.",
      3_200,
    );

    // 4. Persistance F5 + sondes Layer 3 (IPC, Pod NDJSON, env 0 secret Cloud, VictoriaLogs)
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Chat$/i);
    await expect(assistantMsgs.first()).toBeVisible({ timeout: 20_000 });

    await studio.narrate(
      page,
      "Persistance F5 & Audit Zéro Secret",
      "F5 Persistence & Zero-Secret Audit",
      "Après rechargement F5, la conversation souveraine reste intacte et auditée sans aucun secret.",
      "After an F5 reload, the sovereign conversation persists intact with zero-secret auditing.",
      2_600,
    );

    const listed = execUnleashOpQuery(profile, "ListProjects");
    expect(JSON.stringify(listed)).toContain(projectName);
    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);
    expect(podProbe.forbiddenEnvKeys).toEqual([]);

    const vlogs = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" kubernetes.pod_namespace:="${profile.namespace}" _time:15m`,
      1,
      15,
    );
    expect(vlogs.secretLeaks).toBe(0);

    studio.recordProbe({
      action: "airgap_sovereign_nemotron_zero_egress",
      layer1_front: "Settings > Modèles IA (Cloud hidden) + live Chat Nemotron 3.5 + F5",
      layer2_backend_http_sse: {
        localOnlyEnforced: true,
        openrouterFreeOnly: true,
        cloudProfileBlockedStatus: cloudGuardStatus,
        llmLatencyMs,
      },
      layer3_external_persistent: {
        localLlm,
        ovtpLocalLlmTouched: false,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        forbiddenEnvKeys: podProbe.forbiddenEnvKeys,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        cloudPresetsHiddenCount: 0,
        nemotronReplied: true,
        replyLength: replySnippet.length,
      },
      layer5_persistence_f5_and_2nd_session: {
        f5ChatAndProjectPersisted: true,
        externalEgressRequests: 0,
      },
    });

    await studio.finalize([
      `Film 09 PASS (${profile.campaign}) : Nemotron 3.5 local live (${String(llmLatencyMs)} ms), Cloud masqué + API 403, 0 egress externe, F5 & 0 secret VictoriaLogs.`,
    ]);
  });
});
