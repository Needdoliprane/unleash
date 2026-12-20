// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Provider OpenRouter (`:free` STRICTEMENT UNIQUEMENT) 100 % Live Zero-Secret.
 * Sortie : cloud-providers-live/providers/openrouter-free-only-live-chat.mp4
 *
 * GARDE ABSOLUE : tout modèle ne se terminant pas par `:free` est refusé fail-closed par
 * `assertOpenRouterFreeModel()` avant tout appel API.
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  assertOpenRouterFreeModel,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  getOpenRouterFreeCandidates,
  humanPause,
  loadLocalDevEnvSecrets,
  localWebCommand,
  localWebQuery,
  Pass3AtomicSession,
  probeLocalSqliteProviders,
  provisionLocalSecretKey,
  runLocalProviderProbes,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
} from "./harness";

test.describe("Pass 3 — Provider OpenRouter Live (:free STRICTEMENT UNIQUEMENT)", () => {
  test("OpenRouter :free : wizard, trousseau éphémère, sonde réelle, Chat live & F5 (0 modèle payant)", async ({
    browser,
  }) => {
    const secrets = loadLocalDevEnvSecrets();
    const apiKey = (
      secrets.OPENROUTER_API_KEY ||
      secrets.UNLEASH_DEV_OPENROUTER_API_KEY ||
      ""
    ).trim();
    expect(apiKey.length, "OPENROUTER_API_KEY requise dans .env").toBeGreaterThan(10);

    const freeCandidates = getOpenRouterFreeCandidates();
    expect(freeCandidates.length).toBeGreaterThan(0);
    for (const c of freeCandidates) {
      assertOpenRouterFreeModel(c);
    }

    const session = new Pass3AtomicSession({
      envProfile: "cloud-providers-live",
      screenSlug: "providers",
      actionSlug: "openrouter-free-only-live-chat",
      allowExternalNetwork: true,
    });

    const inst = await startLocalMacosUnleashStack();
    try {
      const auth = await fetchLocalWebSession(inst);
      const projName = `Pass3 OpenRouter Free ${session.runId}`;
      const { principalId, policyRev: initPolicyRev } = await bootstrapLocalProjectAndPolicy(
        inst,
        auth,
        projName,
      );
      let policyRev = initPolicyRev;

      const { context, page } = await session.openBrowserContext(browser);
      await context.setExtraHTTPHeaders({ Authorization: `Bearer ${inst.launchToken}` });
      await page.goto(inst.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 25_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-settings").click();
      await humanPause(page, 800);

      // 1. Assistant fournisseur -> preset OpenRouter
      await page.getByTestId("provider-wizard-open").click();
      const wizard = page.getByTestId("provider-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openrouter").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://openrouter.ai/api/v1",
      );
      await session.captureStep(
        "01-openrouter-wizard-preset",
        "Assistant fournisseur OpenRouter : endpoint HTTPS pré-rempli (politique :free uniquement)",
      );
      await wizard
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizard).toBeHidden({ timeout: 10_000 });

      // 2. Provisionnement hôte Zero-Secret + sélection du 1er modèle :free disponible (zéro payant)
      let selectedModel = "";
      let selectedProfileId = "";
      let selectedQual = "";
      const triedModels: Array<{ model: string; qualification: string }> = [];
      const nowMs = Date.now();

      for (const candidate of freeCandidates) {
        const safeModel = assertOpenRouterFreeModel(candidate);
        const profileId = randomUUID();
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

        let detail: Record<string, unknown> = {};
        const deadline = Date.now() + 35_000;
        let terminalState = "";
        let terminalOutcome = "";
        while (Date.now() < deadline) {
          detail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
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
            break;
          }
          await new Promise((r) => setTimeout(r, 800));
        }

        triedModels.push({
          model: safeModel,
          qualification: `${terminalState}:${terminalOutcome}`,
        });
        if (terminalState === "ended" && terminalOutcome === "succeeded") {
          selectedModel = safeModel;
          selectedProfileId = profileId;
          selectedQual = `${terminalState}:${terminalOutcome}`;
          break;
        }
      }

      expect(
        selectedModel,
        `Aucun modèle OpenRouter :free n'a passé la sonde (${JSON.stringify(triedModels)})`,
      ).toMatch(/:free$/);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-settings").click();
      await expect(
        page
          .getByText(new RegExp(selectedModel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "i"))
          .first(),
      ).toBeVisible({
        timeout: 15_000,
      });
      await session.captureStep(
        "02-openrouter-free-profile-qualified",
        `Profil OpenRouter :free (${selectedModel}) qualifié`,
      );

      // 3. Chat réel OpenRouter :free + F5 + SQLite
      await page.locator("#space-tab-chat").click();
      await page.getByTestId("chat-quick-model-trigger").click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      const optById = modelDialog.locator(`[data-testid^="model-combobox-option-"]`, {
        hasText: selectedModel,
      });
      if (
        await optById
          .first()
          .isVisible({ timeout: 4_000 })
          .catch(() => false)
      ) {
        await optById.first().click();
      } else {
        await modelDialog.getByText(selectedModel, { exact: false }).first().click();
      }
      // Régler la limite de jetons à 1024 pour laisser de la marge au raisonnement du modèle :free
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
      await page.keyboard.press("Escape").catch(() => {});

      await page
        .getByTestId("chat-composer-input")
        .fill("Dis simplement bonjour en une courte phrase en français.");
      await page.getByTestId("chat-composer-send").click();

      const assistantReplies = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantReplies.last()).toBeVisible({ timeout: 75_000 });
      await expect(assistantReplies.last()).toContainText(/\S{10,}/, { timeout: 75_000 });
      await humanPause(page, 1000);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-chat").click();
      await expect(assistantReplies.first()).toBeVisible({ timeout: 20_000 });
      await session.captureStep(
        "03-openrouter-free-live-chat-f5",
        `OpenRouter :free (${selectedModel}) : réponse réelle persistée après F5`,
        { isHeroThumbnail: true },
      );

      const sql = probeLocalSqliteProviders(inst.dataDir);
      expect(sql.integrity_ok).toBe(true);
      expect(sql.provider_profiles_total).toBeGreaterThanOrEqual(1);
      expect(sql.model_calls_total).toBeGreaterThanOrEqual(1);
      expect(sql.replay_workers_active).toBe(0);
      expect(sql.capacity_reservations_held).toBe(0);

      session.recordProbe({
        action: "openrouter_free_only_live_chat",
        layer1_front: `OpenRouter :free (${selectedModel}) — 0 modèle payant, sonde réelle & Chat live`,
        layer2_backend_http_sse: {
          profileId: selectedProfileId,
          probeOutcome: selectedQual,
          freeOnlyEnforced: true,
          triedModels,
        },
        layer3_external_persistent: {
          sqliteUserVersion: sql.user_version,
          integrityOk: sql.integrity_ok,
          providerProfilesTotal: sql.provider_profiles_total,
          modelCallsTotal: sql.model_calls_total,
        },
        layer4_ui_return: { assistantMessageRendered: true },
        layer5_persistence_f5_and_2nd_session: { messagePersistedAfterReload: true },
      });

      await session.finalize([
        `OpenRouter :free uniquement (${selectedModel}) 100 % live Zero-Secret validé (0 modèle payant, Chat, F5, SQLite integrity_check=ok).`,
      ]);
    } finally {
      await inst.cleanup();
    }
  });
});
