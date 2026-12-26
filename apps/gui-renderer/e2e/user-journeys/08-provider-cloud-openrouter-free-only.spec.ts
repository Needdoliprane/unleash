// SPDX-License-Identifier: Apache-2.0
/**
 * Film 08 — Fournisseur Cloud OpenRouter (`:free` STRICTEMENT UNIQUEMENT · `OPENROUTER_FREE_ONLY=true`).
 *
 * Profils supportés :
 * - `OVPT_TARGET_ENV=qa OVPT_TARGET_PROFILE=cloud` -> `qa-cloud/08-provider-cloud-openrouter-free-only.mp4`
 *   + sous-titres FR/EN + `.probes.json`
 * - `OVPT_TARGET_ENV=dev OVPT_TARGET_PROFILE=cloud` -> `dev-cloud/08-provider-cloud-openrouter-free-only.probes.json` (`0` `.mp4`)
 *
 * GARDE ABSOLUE (`AUD-P5-UNLEASH-003`) :
 * - `OPENROUTER_FREE_ONLY=true` actif côté K8s (`qa-cloud`/`dev-cloud`) ET côté pile locale.
 * - Tout modèle candidat OpenRouter passe obligatoirement par `assertOpenRouterFreeModel()` (`*:free`).
 * - Preuve explicite HTTP `403` fail-closed sur `profile.unleashUrl` (`qa-cloud`/`dev-cloud`) ET en local
 *   lors d'une tentative `SetProviderProfile` avec un modèle OpenRouter payant (`openai/gpt-6-luna`).
 * - Fallback automatique entre candidats `:free` en cas de HTTP 429 upstream sur le pool gratuit public.
 */

import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import {
  assertNoSecretLeak,
  assertOpenRouterFreeModel,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  getOpenRouterFreeCandidates,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loadLocalDevEnvSecrets,
  localWebCommand,
  localWebQuery,
  loginViaKeycloak,
  navigateSpace,
  probeLocalSqliteProviders,
  probeUnleashPodNdjsonAndEnv,
  provisionLocalSecretKey,
  runLocalProviderProbes,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

const KNOWN_OPENROUTER_FREE_FALLBACKS = [
  "liquid/lfm-3-1.7b:free",
  "nvidia/nemotron-3.5-lightning:free",
  "nvidia/nemotron-3.5-super-vl:free",
  "google/gemma-4-26b-a4b-it:free",
  "google/gemma-4-31b-it:free",
] as const;

async function selectOpenRouterModelInChat(page: Page, modelId: string): Promise<void> {
  await page.getByTestId("chat-quick-model-trigger").click();
  const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
  await expect(modelDialog).toBeVisible({ timeout: 10_000 });
  // Régler max_tokens=1024 AVANT la sélection du modèle (la sélection ferme la fenêtre)
  const optsSummary = modelDialog
    .locator("details > summary", { hasText: /Options de réponse/i })
    .first();
  if (await optsSummary.isVisible({ timeout: 2_000 }).catch(() => false)) {
    await optsSummary.click();
    const maxTokInput = modelDialog.getByLabel(/Longueur maximale de réponse/i).first();
    if (await maxTokInput.isVisible({ timeout: 2_000 }).catch(() => false)) {
      await maxTokInput.fill("1024");
    }
  }
  const optById = modelDialog.locator(`[data-testid^="model-combobox-option-"]`, {
    hasText: modelId,
  });
  if (
    await optById
      .first()
      .isVisible({ timeout: 4_000 })
      .catch(() => false)
  ) {
    await optById.first().click();
  } else {
    await modelDialog.getByText(modelId, { exact: false }).first().click();
  }
  await page.keyboard.press("Escape").catch(() => {});
}

test.describe("User Journey 08 — Fournisseur Cloud OpenRouter (:free STRICT · Zero-Secret)", () => {
  test("OpenRouter :free : rejet 403 modèle payant (K8s+local), wizard INV-052, sonde :free, Fiche complète, Chat live, export .md & F5", async ({
    browser,
  }) => {
    test.setTimeout(420_000);
    const profile = loadActiveProfile();
    expect(profile.profile, "Film 08 exige OVPT_TARGET_PROFILE=cloud").toBe("cloud");
    expect(profile.localOnlyEnforced).toBe(false);

    const secrets = loadLocalDevEnvSecrets();
    const apiKey = (
      secrets.OPENROUTER_API_KEY ||
      secrets.UNLEASH_DEV_OPENROUTER_API_KEY ||
      ""
    ).trim();
    expect(apiKey.length, "OPENROUTER_API_KEY requise dans .env").toBeGreaterThan(10);

    // Vérifier de façon synchrone que la garde client refuse fail-closed tout modèle non-:free
    expect(() => assertOpenRouterFreeModel("openai/gpt-6-luna")).toThrow(/fail-closed|:free/i);

    const freeCandidates = Array.from(
      new Set([...KNOWN_OPENROUTER_FREE_FALLBACKS, ...getOpenRouterFreeCandidates()]),
    ).map((candidate) => assertOpenRouterFreeModel(candidate));
    expect(freeCandidates.length).toBeGreaterThan(0);

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "08-provider-cloud-openrouter-free-only",
      profile,
      allowExternalNetwork: true,
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/23-provider-openrouter-free-only.spec.ts + e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts",
        title_fr: "08 — Fournisseur Cloud OpenRouter :free Uniquement (Garde 403 & Chat Live)",
        title_en: "08 — OpenRouter :free-Only Cloud Provider (403 Guard & Live Chat)",
        persona_fr: "Thomas Delacroix — Ingénieur FinOps & IA, Studio Valmont",
        persona_en: "Thomas Delacroix — FinOps & AI Engineer, Studio Valmont",
        promise_fr:
          "Exploiter OpenRouter à coût zéro garanti : tout modèle payant est bloqué HTTP 403 côté serveur (AUD-P5-UNLEASH-003), seuls les modèles *:free sont qualifiés et exécutés en live.",
        promise_en:
          "Run OpenRouter at guaranteed zero spend: any paid model is blocked HTTP 403 server-side (AUD-P5-UNLEASH-003), and only *:free models are qualified and executed live.",
        magic_moments_fr: [
          "Rejet HTTP 403 fail-closed prouvé sur le cluster K8s actif pour un modèle OpenRouter payant",
          "Assistant OpenRouter Zero-Secret INV-052 filtrant strictement les modèles :free",
          "Qualification automatique sur le pool OpenRouter :free avec bascule résiliente anti-429",
          "Chat live gratuit à 0 USD, Fiche complète sans clé en clair, export Markdown et persistance F5",
        ],
        magic_moments_en: [
          "Fail-closed HTTP 403 rejection proven on the live K8s cluster for a paid OpenRouter model",
          "Zero-Secret INV-052 OpenRouter wizard strictly filtering :free models",
          "Automatic qualification across the :free OpenRouter pool with resilient 429 fallback",
          "Zero-USD live Chat, clean full detail card, Markdown export, and F5 persistence",
        ],
        limits_tested_fr: [
          "SetProviderProfile avec openai/gpt-6-luna sur OpenRouter rejeté 403 sur K8s et en local",
          "Assertion assertOpenRouterFreeModel() appliquée sur 100 % des modèles candidats",
          "Zéro clé OpenRouter saisie dans le navigateur (INV-052) et zéro fuite dans les logs",
        ],
        limits_tested_en: [
          "SetProviderProfile with openai/gpt-6-luna on OpenRouter rejected 403 on K8s and locally",
          "assertOpenRouterFreeModel() enforced on 100% of candidate models",
          "Zero OpenRouter key entry in the browser (INV-052) and zero log or probe leaks",
        ],
        connected_products: ["unleash", "openrouter-free", "keycloak-sso", "macos-keychain"],
      },
    });

    studio.allowHttpError(/\/api\/v1\/command\/SetProviderProfile/, 403);

    // 0. Preuve K8s (`qa-cloud` / `dev-cloud`) : auth/status openrouter_free_only=true + rejet HTTP 403 sur modèle payant (`AUD-P5-UNLEASH-003`)
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    let k8sCtx: BrowserContext | null = null;
    let k8sPaidGuardStatus = 0;
    let k8sPaidGuardBody = "";
    let k8sCapabilities: Record<string, unknown> = {};
    try {
      k8sCtx = await browser.newContext({
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
        timezoneId: "Europe/Paris",
      });
      const k8sPage = await k8sCtx.newPage();
      await loginViaKeycloak(k8sPage, profile.unleashUrl, operator);
      await waitUnleashConnected(k8sPage);

      const k8sCheck = await k8sPage.evaluate(async () => {
        const stResp = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
        const stJson = (await stResp.json()) as {
          csrf_token?: string;
          capabilities?: Record<string, unknown>;
          data_workspace_scope?: { slug?: string } | null;
        };
        const headers: Record<string, string> = {
          "content-type": "application/json",
          "x-unleash-csrf": stJson.csrf_token ?? "",
        };
        const wsSlug = stJson.data_workspace_scope?.slug;
        if (typeof wsSlug === "string" && wsSlug.length > 0) {
          headers["x-unleash-workspace"] = wsSlug;
        }
        const guardResp = await fetch("/api/v1/command/SetProviderProfile", {
          method: "POST",
          credentials: "same-origin",
          headers,
          body: JSON.stringify({
            command_id: crypto.randomUUID(),
            aggregate_id: crypto.randomUUID(),
            project_id: null,
            expected_revision: 0,
            payload: {
              provider_kind: "openrouter",
              placement_class: "external_cloud",
              locality: "approved_remote",
              endpoint: "https://openrouter.ai/api/v1",
              model: "openai/gpt-6-luna",
            },
          }),
        });
        return {
          authStatus: stResp.status,
          capabilities: stJson.capabilities ?? {},
          guardStatus: guardResp.status,
          guardBody: await guardResp.text(),
        };
      });

      assertNoSecretLeak(JSON.stringify(k8sCheck), "k8s openrouter 403 check");
      expect(k8sCheck.authStatus).toBe(200);
      k8sCapabilities = k8sCheck.capabilities;
      expect(k8sCapabilities.openrouter_free_only).toBe(true);
      expect(k8sCapabilities.local_only_enforced).toBe(false);
      k8sPaidGuardStatus = k8sCheck.guardStatus;
      k8sPaidGuardBody = k8sCheck.guardBody.slice(0, 240);
      expect(
        k8sPaidGuardStatus,
        `K8s ${profile.campaign} doit rejeter OpenRouter payant en 403 (${k8sPaidGuardBody})`,
      ).toBe(403);
      expect(k8sPaidGuardBody).toMatch(/OPENROUTER_FREE_ONLY|modèles OpenRouter/i);
    } finally {
      await k8sCtx?.close().catch(() => {});
    }

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    // 1. Démarrer la pile locale macOS Unleash avec OPENROUTER_FREE_ONLY=true strict
    const prevOpenRouterFreeEnv = process.env.OPENROUTER_FREE_ONLY;
    process.env.OPENROUTER_FREE_ONLY = "true";
    const inst = await startLocalMacosUnleashStack();
    try {
      const auth = await fetchLocalWebSession(inst);

      // Prouver aussi côté local unleash-web que tout modèle OpenRouter payant est bloqué 403
      const localPaidGuard = await localWebCommand(inst, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          provider_kind: "openrouter",
          placement_class: "external_cloud",
          locality: "approved_remote",
          endpoint: "https://openrouter.ai/api/v1",
          model: "openai/gpt-6-luna",
        },
      });
      assertNoSecretLeak(localPaidGuard.raw, "local openrouter 403 check");
      expect(localPaidGuard.status, localPaidGuard.raw).toBe(403);
      expect(localPaidGuard.raw).toMatch(/OPENROUTER_FREE_ONLY|modèles OpenRouter/i);

      const projName = `e2e-${studio.runId}-Studio-Valmont-OpenRouter-Free`;
      const { principalId, policyRev: initPolicyRev } = await bootstrapLocalProjectAndPolicy(
        inst,
        auth,
        projName,
      );
      let policyRev = initPolicyRev;

      const { context, page } = await studio.openBrowserContext(browser, {
        acceptDownloads: true,
      });
      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst.launchToken}` });
      await page.goto(inst.baseUrl, { waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, projName);
      await navigateSpace(page, /^Paramètres$/i);
      await expect(page.getByRole("heading", { name: "Profils de modèles" })).toBeVisible({
        timeout: 15_000,
      });

      await studio.narrate(
        page,
        "Studio Valmont — Politique OpenRouter :free",
        "Studio Valmont — OpenRouter :free-Only Policy",
        "Thomas Delacroix déploie OpenRouter sous OPENROUTER_FREE_ONLY=true : tout modèle payant renvoie 403.",
        "Thomas Delacroix configures OpenRouter under OPENROUTER_FREE_ONLY=true: paid models return 403.",
        3_000,
      );

      // 2. Parcours ProviderSetupWizard -> OpenRouter -> endpoint pré-rempli + garde-fou INV-052
      await page.getByTestId("provider-wizard-open").click();
      const wizard = page.getByTestId("provider-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openrouter").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://openrouter.ai/api/v1",
      );

      await studio.narrate(
        page,
        "Assistant OpenRouter : Endpoint HTTPS & Filtre :free",
        "OpenRouter Wizard: HTTPS Endpoint & :free Filter",
        "L'assistant pré-remplit https://openrouter.ai/api/v1 et masque les modèles payants.",
        "The wizard prefills https://openrouter.ai/api/v1 and hides paid catalog models.",
        2_600,
      );

      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-wizard-save").click();
      await expect(wizard).toContainText(/provisionnées côté hôte|jamais saisies/i, {
        timeout: 10_000,
      });

      await studio.narrate(
        page,
        "Garde-fou Zero-Secret INV-052 Validé",
        "INV-052 Zero-Secret Guard Validated",
        "Aucune clé OpenRouter n'est saisie dans le navigateur : le coffre OS prend le relais.",
        "No OpenRouter key is typed into the browser: the OS keychain handles secret storage.",
        2_800,
      );

      await wizard
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizard).toBeHidden({ timeout: 10_000 });

      // 3. Provisionner & qualifier un modèle OpenRouter :free disponible (résilient aux HTTP 429)
      const triedModels: Array<{ model: string; qualification: string }> = [];
      const qualifiedPool: Array<{
        model: string;
        profileId: string;
        probeOutcome: Record<string, unknown> | null;
      }> = [];

      const provisionAndProbeCandidate = async (
        candidate: string,
      ): Promise<{
        ok: boolean;
        model: string;
        profileId: string;
        probeOutcome: Record<string, unknown> | null;
      }> => {
        const safeModel = assertOpenRouterFreeModel(candidate);
        const profileId = randomUUID();
        const nowMs = Date.now();
        const opaqueRef = await provisionLocalSecretKey(
          inst,
          auth,
          profileId,
          apiKey,
          `openrouter-${safeModel}`,
        );
        const setProf = await localWebCommand(inst, auth, "SetProviderProfile", {
          projectId: null,
          aggregateId: profileId,
          expectedRevision: 0,
          payload: {
            provider_kind: "openrouter",
            dialect: { kind: "openai_chat_completions", version: 1 },
            endpoint: "https://openrouter.ai/api/v1",
            model: safeModel,
            locality: "approved_remote",
            server_management: "user_managed",
            auth: { kind: "secret_ref", secret_ref: opaqueRef },
            limits: {
              max_inflight: 4,
              connect_timeout_ms: 12_000,
              queue_timeout_ms: 12_000,
              load_timeout_ms: 20_000,
              first_token_timeout_ms: 30_000,
              generation_timeout_ms: 55_000,
            },
            declared_capabilities: ["text_generation"],
            pricing: {
              kind: "user_declared",
              entry: {
                currency: "USD",
                input_micros_per_million: 0,
                cached_input_micros_per_million: null,
                cache_write_micros_per_million: null,
                output_micros_per_million: 0,
                observed_at_ms: nowMs,
                valid_until_ms: nowMs + 365 * 86_400_000,
                source_url: null,
              },
              stale_policy: "warn",
            },
            extra_headers: { "X-Unleash-Profile-Label": `OpenRouter Free (${safeModel})` },
          },
        });
        expect(setProf.status, setProf.raw).toBe(200);

        const probeOut = await runLocalProviderProbes(inst, auth, {
          principalId,
          policyRev,
          profileId,
          locality: "approved_remote",
          phases: ["connect", "generation_probe"],
        });
        policyRev = probeOut.policyRev;

        let latestObj: Record<string, unknown> | null = null;
        let terminalState = "";
        let terminalOutcome = "";
        const deadline = Date.now() + 35_000;
        while (Date.now() < deadline) {
          const detail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
            profile_id: profileId,
            profile_version: 1,
          });
          const latest =
            detail.latest_probe_outcome && typeof detail.latest_probe_outcome === "object"
              ? (detail.latest_probe_outcome as Record<string, unknown>)
              : null;
          const ph = typeof latest?.phase === "string" ? latest.phase : "";
          const st = typeof latest?.state === "string" ? latest.state : "";
          const oc = typeof latest?.outcome === "string" ? latest.outcome : "";
          if (ph === "generation_probe" && /^(ended|failed|cancelled)$/.test(st)) {
            terminalState = st;
            terminalOutcome = oc;
            latestObj = latest;
            break;
          }
          await new Promise((r) => setTimeout(r, 800));
        }

        triedModels.push({
          model: safeModel,
          qualification: `${terminalState || "timeout"}:${terminalOutcome || "none"}`,
        });
        return {
          ok: terminalState === "ended" && terminalOutcome === "succeeded",
          model: safeModel,
          profileId,
          probeOutcome: latestObj,
        };
      };

      let candidateCursor = 0;
      for (; candidateCursor < freeCandidates.length; candidateCursor += 1) {
        const candidate = freeCandidates[candidateCursor];
        if (!candidate) continue;
        const result = await provisionAndProbeCandidate(candidate);
        if (result.ok) {
          qualifiedPool.push({
            model: result.model,
            profileId: result.profileId,
            probeOutcome: result.probeOutcome,
          });
          candidateCursor += 1;
          break;
        }
      }

      const firstQualified = qualifiedPool[0];
      expect(
        firstQualified?.model ?? "",
        `Aucun modèle OpenRouter :free n'a passé la sonde (${JSON.stringify(triedModels)})`,
      ).toMatch(/:free$/);

      let activeModel = assertOpenRouterFreeModel(firstQualified?.model ?? "");
      let activeProfileId = firstQualified?.profileId ?? "";
      let activeProbeOutcome = firstQualified?.probeOutcome ?? null;

      // 4. Vérification UI du profil qualifié + StructuredDetailModal (0 clé en clair)
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, projName);
      await navigateSpace(page, /^Paramètres$/i);
      await expect(
        page.getByText(new RegExp(activeModel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "i")).first(),
      ).toBeVisible({ timeout: 15_000 });

      await studio.narrate(
        page,
        "Profil OpenRouter :free Qualifié à 0 USD",
        "Zero-USD OpenRouter :free Profile Qualified",
        `Le modèle gratuit ${activeModel} a réussi sa sonde réelle à 0 USD.`,
        `The free model ${activeModel} passed its live generation probe at $0 cost.`,
        2_800,
      );

      const overflowBtn = page.getByTestId(`provider-profile-actions-${activeProfileId}`);
      await expect(overflowBtn).toBeVisible({ timeout: 10_000 });
      await overflowBtn.click();
      await page.getByTestId(`structured-detail-open-provider-${activeProfileId}`).click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("structured-detail-raw-toggle").click();
      await expect(page.getByTestId("structured-detail-raw")).toBeVisible({ timeout: 5_000 });
      const detailText = await detailModal.innerText();
      assertNoSecretLeak(detailText, "StructuredDetailModal OpenRouter");
      expect(detailText).not.toContain(apiKey);

      await studio.narrate(
        page,
        "Fiche Complète : Tarif 0 USD & Zéro Secret",
        "Full Card: $0 Pricing & Zero Secrets",
        "La fiche complète confirme le tarif 0 USD, le suffixe :free et zéro clé en clair.",
        "The full detail card confirms $0 pricing, the :free suffix, and zero plaintext keys.",
        2_800,
      );

      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden({ timeout: 5_000 });

      // 5. Chat live réel avec modèle OpenRouter :free (+ fallback anti-429 si rate-limit pendant le Chat)
      await navigateSpace(page, /^Chat$/i);
      await studio.narrate(
        page,
        "Chat Live sur Modèle OpenRouter :free",
        "Live Chat on OpenRouter :free Model",
        "Thomas sélectionne le modèle :free qualifié et lance un échange en direct dans le Chat.",
        "Thomas selects the qualified :free model and starts a live Chat conversation.",
        2_400,
      );

      const assistantReplies = page.locator(
        '#space-panel-chat article.chat-message[data-assistant="true"]',
      );
      let replyText = "";
      let llmLatencyMs = 0;

      for (let chatAttempt = 0; chatAttempt < 3; chatAttempt += 1) {
        if (chatAttempt > 0) {
          // Bascule résiliente vers un autre candidat :free si le premier a subi un 429 upstream
          let fallbackFound = false;
          for (; candidateCursor < freeCandidates.length; candidateCursor += 1) {
            const nextCandidate = freeCandidates[candidateCursor];
            if (!nextCandidate) continue;
            const probed = await provisionAndProbeCandidate(nextCandidate);
            if (probed.ok) {
              activeModel = assertOpenRouterFreeModel(probed.model);
              activeProfileId = probed.profileId;
              activeProbeOutcome = probed.probeOutcome;
              candidateCursor += 1;
              fallbackFound = true;
              break;
            }
          }
          if (!fallbackFound) break;

          await page.reload({ waitUntil: "domcontentloaded" });
          await waitUnleashConnected(page);
          await selectAndVerifyProjectInTopBar(page, projName);
          await navigateSpace(page, /^Chat$/i);
          const newQuestionBtn = page.getByRole("button", { name: /Nouvelle question/i }).first();
          if (await newQuestionBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
            await newQuestionBtn.click();
          }
        }

        await selectOpenRouterModelInChat(page, activeModel);
        const composer = page.getByTestId("chat-composer-input").first();
        await expect(composer).toBeVisible({ timeout: 10_000 });
        await studio.typeHuman(
          page,
          composer,
          "Explique en deux phrases courtes l'intérêt de bloquer les modèles payants par défaut.",
        );
        const prevCount = await assistantReplies.count();
        const t0 = Date.now();
        await page.getByTestId("chat-composer-send").first().click();

        const settled = await page
          .waitForFunction(
            (minCount: number) => {
              const nodes = Array.from(
                document.querySelectorAll(
                  '#space-panel-chat article.chat-message[data-assistant="true"]',
                ),
              );
              if (nodes.length <= minCount) return false;
              const last = nodes[nodes.length - 1];
              const txt = (last?.textContent ?? "").trim();
              return txt.length > 20 && !txt.includes("En attente de traitement");
            },
            prevCount,
            { timeout: 45_000 },
          )
          .then(() => true)
          .catch(() => false);

        if (settled) {
          const candidateReply = ((await assistantReplies.last().innerText()) || "").trim();
          const failedTurn =
            /n’a pas pu être produite|n'a pas pu être produite|Résultat de génération inconnu|indisponible|429/i.test(
              candidateReply,
            );
          if (!failedTurn && candidateReply.length > 20) {
            replyText = candidateReply;
            llmLatencyMs = Date.now() - t0;
            break;
          }
        }
      }

      assertNoSecretLeak(replyText, "OpenRouter :free live chat reply");
      expect(
        replyText.length,
        `Réponse OpenRouter :free attendue (${activeModel}, essais=${JSON.stringify(triedModels)})`,
      ).toBeGreaterThan(20);
      expect(activeModel).toMatch(/:free$/);
      await humanPause(page, 800);

      await studio.narrate(
        page,
        "Réponse Gratuite Reçue en Direct",
        "Live Zero-Spend Answer Received",
        `Réponse live reçue via ${activeModel} : zéro dépense et contrôle FinOps total.`,
        `Live reply received from ${activeModel}: zero spend and full FinOps governance.`,
        3_000,
      );

      // Export Markdown vérifié
      const exportBtn = page.getByTestId("chat-export-markdown");
      await expect(exportBtn).toBeEnabled({ timeout: 10_000 });
      const [download] = await Promise.all([page.waitForEvent("download"), exportBtn.click()]);
      const exportedFilename = download.suggestedFilename();
      expect(exportedFilename).toMatch(/\.md$/i);
      const exportedPath = await download.path();
      let exportedLength = 0;
      if (exportedPath) {
        const mdContent = readFileSync(exportedPath, "utf8");
        assertNoSecretLeak(mdContent, "OpenRouter exported markdown");
        exportedLength = mdContent.length;
        expect(exportedLength).toBeGreaterThan(30);
      }

      // Persistance F5
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, projName);
      await navigateSpace(page, /^Chat$/i);
      await expect(assistantReplies.first()).toBeVisible({ timeout: 20_000 });

      await studio.narrate(
        page,
        "Export Markdown, Persistance F5 & Garde 403 Prouvée",
        "Markdown Export, F5 Persistence & 403 Guard Proven",
        "Export .md, persistance F5, rejet 403 des modèles payants et SQLite sain sont confirmés.",
        "Markdown export, F5 persistence, paid-model 403 block, and healthy SQLite are confirmed.",
        2_800,
      );

      const sql = probeLocalSqliteProviders(inst.dataDir);
      expect(sql.integrity_ok).toBe(true);
      expect(sql.provider_profiles_total).toBeGreaterThanOrEqual(1);
      expect(sql.model_calls_total).toBeGreaterThanOrEqual(1);
      expect(sql.replay_workers_active).toBe(0);
      expect(sql.capacity_reservations_held).toBe(0);

      studio.recordProbe({
        action: "provider_cloud_openrouter_free_only_live",
        layer1_front: `OpenRouter :free (${activeModel}) : garde 403 K8s+local, wizard INV-052, StructuredDetailModal, Chat live, export .md & F5`,
        layer2_backend_http_sse: {
          selectedModel: activeModel,
          selectedProfileId: activeProfileId,
          openrouterFreeOnlyEnforced: true,
          k8sPaidModelRejectedStatus: k8sPaidGuardStatus,
          localPaidModelRejectedStatus: localPaidGuard.status,
          k8sCapabilities,
          llmLatencyMs,
          triedModels,
        },
        layer3_external_persistent: {
          sqliteUserVersion: sql.user_version,
          integrityOk: sql.integrity_ok,
          providerProfilesTotal: sql.provider_profiles_total,
          modelCallsTotal: sql.model_calls_total,
          latestProbeOutcome: activeProbeOutcome,
          k8sPod: podProbe.pod,
          k8sNdjsonInvalid: podProbe.invalidJsonLines,
          k8sSecretHits: podProbe.secretHits,
        },
        layer4_ui_return: {
          wizardZeroSecretGuardProven: true,
          structuredDetailZeroKeyLeak: true,
          assistantReplyLength: replyText.length,
          exportedFilename,
          exportedLength,
        },
        layer5_persistence_f5_and_2nd_session: {
          messagePersistedAfterReload: true,
        },
      });

      await studio.finalize([
        `Film 08 PASS (${profile.campaign}) : OpenRouter :free (${activeModel}, ${String(llmLatencyMs)} ms), rejet 403 payant prouvé sur ${profile.campaign} (${String(k8sPaidGuardStatus)}) et local (${String(localPaidGuard.status)}), INV-052, StructuredDetailModal, export ${exportedFilename}, F5 & SQLite integrity_ok=true.`,
      ]);
    } finally {
      if (prevOpenRouterFreeEnv === undefined) {
        delete process.env.OPENROUTER_FREE_ONLY;
      } else {
        process.env.OPENROUTER_FREE_ONLY = prevOpenRouterFreeEnv;
      }
      await inst.cleanup();
    }
  });
});
