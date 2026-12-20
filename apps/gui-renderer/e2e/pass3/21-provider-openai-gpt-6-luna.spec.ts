// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Provider OpenAI (`gpt-6-luna`) 100 % Live Zero-Secret.
 * Sortie : cloud-providers-live/providers/openai-gpt-6-luna-live-chat.mp4
 */

import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  ALLOWED_PAID_MODELS,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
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

test.describe("Pass 3 — Provider OpenAI Live (gpt-6-luna)", () => {
  test("OpenAI gpt-6-luna : wizard INV-052, trousseau éphémère, sonde réelle, menu ..., Chat live & F5", async ({
    browser,
  }) => {
    const secrets = loadLocalDevEnvSecrets();
    const apiKey = secrets.UNLEASH_DEV_OPENAI_API_KEY?.trim() ?? "";
    const model = (secrets.UNLEASH_LIVE_TEST_OPENAI_MODEL || "gpt-6-luna").trim();
    expect(apiKey.length, "UNLEASH_DEV_OPENAI_API_KEY requise dans .env").toBeGreaterThan(10);
    expect(ALLOWED_PAID_MODELS.has(model), `Modèle OpenAI autorisé uniquement (${model})`).toBe(
      true,
    );

    const session = new Pass3AtomicSession({
      envProfile: "cloud-providers-live",
      screenSlug: "providers",
      actionSlug: "openai-gpt-6-luna-live-chat",
      allowExternalNetwork: true,
    });

    const inst = await startLocalMacosUnleashStack();
    try {
      const auth = await fetchLocalWebSession(inst);
      const projName = `Pass3 OpenAI ${session.runId}`;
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
      await humanPause(page, 900);

      // 1. Parcours réel du ProviderSetupWizard -> OpenAI -> preuve garde-fou INV-052
      await page.getByTestId("provider-wizard-open").click();
      const wizard = page.getByTestId("provider-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openai").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://api.openai.com/v1",
      );
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-wizard-save").click();
      await expect(wizard).toContainText(/provisionnées côté hôte|jamais saisies/i, {
        timeout: 10_000,
      });
      await session.harvestDomInventory(page, "provider-wizard-openai");
      await session.captureStep(
        "01-openai-wizard-inv052",
        "Assistant fournisseur OpenAI : garde-fou Zero-Secret INV-052",
      );
      await wizard
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizard).toBeHidden({ timeout: 10_000 });

      // 2. Provisionnement hôte Zero-Secret (trousseau macOS isolé éphémère) + profil OpenAI gpt-6-luna
      const profileId = randomUUID();
      const opaqueRef = await provisionLocalSecretKey(inst, auth, profileId, apiKey, "openai");
      const nowMs = Date.now();
      const setProf = await localWebCommand(inst, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: profileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "openai",
          dialect: { kind: "openai_responses", version: 1 },
          endpoint: "https://api.openai.com/v1",
          model,
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: opaqueRef },
          limits: {
            max_inflight: 4,
            connect_timeout_ms: 10_000,
            queue_timeout_ms: 10_000,
            load_timeout_ms: 15_000,
            first_token_timeout_ms: 25_000,
            generation_timeout_ms: 45_000,
          },
          declared_capabilities: ["text_generation", "streaming"],
          pricing: {
            kind: "user_import",
            entry: {
              currency: "USD",
              input_micros_per_million: 150_000,
              cached_input_micros_per_million: null,
              cache_write_micros_per_million: null,
              output_micros_per_million: 600_000,
              observed_at_ms: nowMs,
              valid_until_ms: nowMs + 365 * 86_400_000,
              source_url: null,
            },
            stale_policy: "warn",
          },
          extra_headers: { "X-Unleash-Profile-Label": `OpenAI ${model} Pass 3` },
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

      // Attendre issue terminale réelle de la sonde generation_probe (`outcome == "succeeded"`)
      let profDetail: Record<string, unknown> = {};
      await expect
        .poll(
          async () => {
            profDetail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
              profile_id: profileId,
              profile_version: 1,
            });
            const latest =
              profDetail.latest_probe_outcome && typeof profDetail.latest_probe_outcome === "object"
                ? (profDetail.latest_probe_outcome as Record<string, unknown>)
                : null;
            const ph = typeof latest?.phase === "string" ? latest.phase : "";
            const st = typeof latest?.state === "string" ? latest.state : "";
            const oc = typeof latest?.outcome === "string" ? latest.outcome : "";
            return `${ph}:${st}:${oc}`;
          },
          { timeout: 35_000, intervals: [500, 1000, 1500] },
        )
        .toBe("generation_probe:ended:succeeded");

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-settings").click();
      await expect(page.getByText(new RegExp(`OpenAI ${model}|${model}`, "i")).first()).toBeVisible(
        {
          timeout: 15_000,
        },
      );

      // Exercer menu overflow "..." du profil -> Fiche complète (StructuredDetailModal) -> source brute -> fermer
      const overflowBtn = page.getByTestId(`provider-profile-actions-${profileId}`);
      await expect(overflowBtn).toBeVisible({ timeout: 10_000 });
      await overflowBtn.click();
      await page.getByTestId(`structured-detail-open-provider-${profileId}`).click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("structured-detail-raw-toggle").click();
      await expect(page.getByTestId("structured-detail-raw")).toBeVisible({ timeout: 5_000 });
      await session.captureStep(
        "02-openai-profile-structured-detail",
        `Profil OpenAI (${model}) qualifié + Fiche complète (StructuredDetailModal)`,
      );
      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden({ timeout: 5_000 });

      // 3. Chat réel OpenAI + F5 + export Markdown + SQLite
      await page.locator("#space-tab-chat").click();
      await page.getByTestId("chat-quick-model-trigger").click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      await modelDialog.getByTestId(`model-combobox-option-${model}`).first().click();
      await page
        .getByTestId("chat-composer-input")
        .fill(
          "Réponds en une phrase courte en français : OpenAI opérationnel pour Pass 3 Unleash.",
        );
      await page.getByTestId("chat-composer-send").click();

      const assistantReplies = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantReplies.last()).toBeVisible({ timeout: 65_000 });
      await expect(assistantReplies.last()).toContainText(/\S{12,}/, { timeout: 65_000 });
      await humanPause(page, 1000);

      // Export Markdown
      const exportBtn = page.getByTestId("chat-export-markdown");
      if (await exportBtn.isVisible().catch(() => false)) {
        await exportBtn.click();
        await humanPause(page, 500);
      }

      // Persistance F5
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-chat").click();
      await expect(assistantReplies.first()).toBeVisible({ timeout: 20_000 });
      await session.harvestDomInventory(page, "chat-openai-live");
      await session.captureStep(
        "03-openai-live-chat-f5",
        `OpenAI ${model} : réponse réelle persistée après F5`,
        { isHeroThumbnail: true },
      );

      const sql = probeLocalSqliteProviders(inst.dataDir);
      expect(sql.integrity_ok).toBe(true);
      expect(sql.provider_profiles_total).toBeGreaterThanOrEqual(1);
      expect(sql.model_calls_total).toBeGreaterThanOrEqual(1);
      expect(sql.replay_workers_active).toBe(0);
      expect(sql.capacity_reservations_held).toBe(0);

      session.recordProbe({
        action: "openai_gpt_6_luna_live_chat",
        layer1_front: `OpenAI ${model} : wizard INV-052, trousseau éphémère, menu ..., Fiche complète & Chat live`,
        layer2_backend_http_sse: {
          setProviderProfileStatus: setProf.status,
          probeConnectStatus: probeOut.results.connect?.status ?? 0,
          probeGenerationStatus: probeOut.results.generation_probe?.status ?? 0,
        },
        layer3_external_persistent: {
          sqliteUserVersion: sql.user_version,
          integrityOk: sql.integrity_ok,
          providerProfilesTotal: sql.provider_profiles_total,
          modelCallsTotal: sql.model_calls_total,
          latestProbeOutcome: profDetail.latest_probe_outcome ?? null,
        },
        layer4_ui_return: { assistantMessageRendered: true, structuredDetailChecked: true },
        layer5_persistence_f5_and_2nd_session: { messagePersistedAfterReload: true },
      });

      await session.finalize([
        `OpenAI ${model} 100 % live Zero-Secret validé (trousseau macOS éphémère, sonde, Chat, F5, SQLite integrity_check=ok).`,
      ]);
    } finally {
      await inst.cleanup();
    }
  });
});
