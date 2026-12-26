// SPDX-License-Identifier: Apache-2.0
/**
 * Film 06 — Fournisseur Cloud OpenAI (`gpt-6-luna`) 100 % Live Zero-Secret.
 *
 * Profils supportés :
 * - `OVPT_TARGET_ENV=qa OVPT_TARGET_PROFILE=cloud` -> `qa-cloud/06-provider-cloud-openai-gpt-6-luna.mp4`
 *   + sous-titres FR/EN + `.probes.json`
 * - `OVPT_TARGET_ENV=dev OVPT_TARGET_PROFILE=cloud` -> `dev-cloud/06-provider-cloud-openai-gpt-6-luna.probes.json` (`0` `.mp4`)
 *
 * Garde-fous budget & sécurité :
 * - Modèle payant autorisé UNIQUEMENT : `gpt-6-luna` (`ALLOWED_PAID_MODELS`).
 * - Clé lue via `loadLocalDevEnvSecrets()` (`UNLEASH_DEV_OPENAI_API_KEY`), provisionnée dans un
 *   trousseau macOS éphémère isolé, JAMAIS saisie dans le navigateur ni affichée/loggée (`INV-052`).
 * - Lien vérifié avec le profil K8s actif (`profile.unleashUrl` `/api/v1/auth/status` + audit NDJSON pod).
 */

import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, test, type BrowserContext } from "@playwright/test";
import {
  ALLOWED_PAID_MODELS,
  assertNoSecretLeak,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  humanPause,
  loadActiveProfile,
  loadLocalDevEnvSecrets,
  localWebCommand,
  localWebQuery,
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

test.describe("User Journey 06 — Fournisseur Cloud OpenAI (gpt-6-luna · Zero-Secret)", () => {
  test("OpenAI gpt-6-luna : wizard INV-052, trousseau éphémère, sonde, Fiche complète, Chat live, export .md & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();
    expect(profile.profile, "Film 06 exige OVPT_TARGET_PROFILE=cloud").toBe("cloud");
    expect(profile.localOnlyEnforced).toBe(false);

    const secrets = loadLocalDevEnvSecrets();
    const apiKey = (secrets.UNLEASH_DEV_OPENAI_API_KEY ?? "").trim();
    const model = (secrets.UNLEASH_LIVE_TEST_OPENAI_MODEL || "gpt-6-luna").trim();
    expect(apiKey.length, "UNLEASH_DEV_OPENAI_API_KEY requise dans .env").toBeGreaterThan(10);
    expect(model, "Film 06 autorise strictement le modèle gpt-6-luna").toBe("gpt-6-luna");
    expect(ALLOWED_PAID_MODELS.has(model), `Modèle OpenAI autorisé uniquement (${model})`).toBe(
      true,
    );

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "06-provider-cloud-openai-gpt-6-luna",
      profile,
      allowExternalNetwork: true,
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/21-provider-openai-gpt-6-luna.spec.ts + e2e/pass5/07-providers-4x-and-local-sqlite-cont012.spec.ts",
        title_fr: "06 — Fournisseur Cloud OpenAI (gpt-6-luna) : Zero-Secret, Sonde & Chat Live",
        title_en: "06 — OpenAI Cloud Provider (gpt-6-luna): Zero-Secret, Probe & Live Chat",
        persona_fr: "Camille Laurent — Architecte IA, Atelier Méridien",
        persona_en: "Camille Laurent — AI Architect, Atelier Méridien",
        promise_fr:
          "Connecter OpenAI gpt-6-luna sans jamais exposer la clé API au navigateur : garde-fou INV-052, trousseau OS isolé, sonde réelle, Chat live, export Markdown et persistance F5.",
        promise_en:
          "Connect OpenAI gpt-6-luna without ever exposing the API key to the browser: INV-052 guard, isolated OS keychain, live probe, live Chat, Markdown export, and F5 persistence.",
        magic_moments_fr: [
          "Assistant fournisseur OpenAI pré-remplissant https://api.openai.com/v1 avec blocage Zero-Secret INV-052",
          "Provisionnement hôte dans un trousseau macOS éphémère suivi d'une sonde generation_probe réussie",
          "Fiche complète StructuredDetailModal vérifiant une référence opaque et zéro clé en clair",
          "Réponse réelle générée en direct par OpenAI gpt-6-luna, exportée en .md et persistée après F5",
        ],
        magic_moments_en: [
          "OpenAI provider wizard prefilling https://api.openai.com/v1 with INV-052 Zero-Secret blocking",
          "Host-side provisioning in an ephemeral macOS keychain followed by a live generation_probe pass",
          "StructuredDetailModal full card proving an opaque reference with zero plaintext keys",
          "Real live reply from OpenAI gpt-6-luna exported to .md and persisted across F5 reload",
        ],
        limits_tested_fr: [
          "Clé API strictement interdite de saisie navigateur (INV-052) et zéro fuite DOM/probes/logs",
          "Budget strict plafonné au seul modèle économique gpt-6-luna (ALLOWED_PAID_MODELS)",
          "Cohérence vérifiée avec le profil Cloud Kubernetes actif (openrouter_free_only=true, NDJSON sain)",
        ],
        limits_tested_en: [
          "API key strictly blocked from browser entry (INV-052) with zero DOM/probe/log leaks",
          "Strict budget guardrail restricted to economy model gpt-6-luna only (ALLOWED_PAID_MODELS)",
          "Verified alignment with the active Kubernetes Cloud profile (openrouter_free_only=true, clean NDJSON)",
        ],
        connected_products: ["unleash", "openai-cloud", "macos-keychain"],
      },
    });

    // 0. Lien vérifié au profil K8s Cloud actif (`qa-cloud` / `dev-cloud`)
    let k8sCtx: BrowserContext | null = null;
    let k8sCapabilities: Record<string, unknown> = {};
    let k8sAuthStatusCode = 0;
    try {
      k8sCtx = await browser.newContext({ ignoreHTTPSErrors: true });
      const statusResp = await k8sCtx.request.get(`${profile.unleashUrl}/api/v1/auth/status`);
      k8sAuthStatusCode = statusResp.status();
      expect(k8sAuthStatusCode).toBe(200);
      const statusBody = (await statusResp.json()) as Record<string, unknown>;
      assertNoSecretLeak(JSON.stringify(statusBody), "k8s auth/status film 06");
      k8sCapabilities =
        statusBody.capabilities && typeof statusBody.capabilities === "object"
          ? (statusBody.capabilities as Record<string, unknown>)
          : {};
      expect(k8sCapabilities.openrouter_free_only).toBe(true);
      expect(k8sCapabilities.local_only_enforced).toBe(false);
    } finally {
      await k8sCtx?.close().catch(() => {});
    }

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    // 1. Démarrer la pile locale macOS Unleash avec trousseau éphémère isolé
    const inst = await startLocalMacosUnleashStack();
    try {
      const auth = await fetchLocalWebSession(inst);
      const projName = `e2e-${studio.runId}-Atelier-Meridien-OpenAI`;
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
        "Atelier Méridien — Préparation OpenAI Cloud",
        "Atelier Méridien — OpenAI Cloud Setup",
        "Camille Laurent ouvre Modèles IA pour connecter OpenAI gpt-6-luna en mode Zero-Secret.",
        "Camille Laurent opens AI Models to connect OpenAI gpt-6-luna in Zero-Secret mode.",
        2_800,
      );

      // 2. Parcours ProviderSetupWizard -> OpenAI -> preuve garde-fou Zero-Secret INV-052
      await page.getByTestId("provider-wizard-open").click();
      const wizard = page.getByTestId("provider-wizard-modal");
      await expect(wizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openai").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://api.openai.com/v1",
      );

      await studio.narrate(
        page,
        "Assistant OpenAI : Endpoint HTTPS Pré-rempli",
        "OpenAI Wizard: Prefilled HTTPS Endpoint",
        "Le préréglage OpenAI pré-remplit l'endpoint chiffré https://api.openai.com/v1.",
        "The OpenAI preset prefills the encrypted endpoint https://api.openai.com/v1.",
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
        "Garde-fou Zero-Secret INV-052 Actif",
        "INV-052 Zero-Secret Guard Enforced",
        "INV-052 bloque toute saisie de clé dans le navigateur : le secret reste côté hôte.",
        "INV-052 blocks browser key entry: the API secret stays strictly host-side.",
        3_000,
      );

      await wizard
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizard).toBeHidden({ timeout: 10_000 });

      // 3. Provisionnement hôte Zero-Secret (trousseau macOS éphémère) + SetProviderProfile + sonde réelle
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
          extra_headers: { "X-Unleash-Profile-Label": `OpenAI ${model} Cloud` },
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
          { timeout: 40_000, intervals: [500, 1000, 1500] },
        )
        .toBe("generation_probe:ended:succeeded");

      // 4. Vérification UI du profil qualifié + StructuredDetailModal (0 clé en clair)
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await selectAndVerifyProjectInTopBar(page, projName);
      await navigateSpace(page, /^Paramètres$/i);
      await expect(page.getByText(new RegExp(`OpenAI ${model}|${model}`, "i")).first()).toBeVisible(
        { timeout: 15_000 },
      );

      await studio.narrate(
        page,
        "Profil OpenAI Qualifié après Sonde Réelle",
        "OpenAI Profile Qualified After Live Probe",
        "La clé est scellée dans le trousseau OS et la sonde OpenAI gpt-6-luna a réussi.",
        "The key is sealed in the OS keychain and the live OpenAI gpt-6-luna probe passed.",
        2_800,
      );

      const overflowBtn = page.getByTestId(`provider-profile-actions-${profileId}`);
      await expect(overflowBtn).toBeVisible({ timeout: 10_000 });
      await overflowBtn.click();
      await page.getByTestId(`structured-detail-open-provider-${profileId}`).click();
      const detailModal = page.getByTestId("structured-detail-modal");
      await expect(detailModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("structured-detail-raw-toggle").click();
      await expect(page.getByTestId("structured-detail-raw")).toBeVisible({ timeout: 5_000 });
      const detailText = await detailModal.innerText();
      assertNoSecretLeak(detailText, "StructuredDetailModal OpenAI");
      expect(detailText).not.toContain(apiKey);

      await studio.narrate(
        page,
        "Fiche Complète : Référence Opaque, Zéro Clé",
        "Full Card: Opaque Reference, Zero Plaintext Key",
        "Dans la fiche complète, seule la référence opaque apparaît : aucune clé API en clair.",
        "In the full detail card, only the opaque reference appears: zero plaintext API keys.",
        2_800,
      );

      await page.getByTestId("structured-detail-close").click();
      await expect(detailModal).toBeHidden({ timeout: 5_000 });

      // 5. Chat live réel avec OpenAI gpt-6-luna + export Markdown + persistance F5
      await navigateSpace(page, /^Chat$/i);
      await page.getByTestId("chat-quick-model-trigger").click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await expect(modelDialog).toBeVisible({ timeout: 10_000 });
      await modelDialog.getByTestId(`model-combobox-option-${model}`).first().click();
      await page.keyboard.press("Escape").catch(() => {});

      await studio.narrate(
        page,
        "Sélection d'OpenAI gpt-6-luna dans le Chat",
        "Selecting OpenAI gpt-6-luna in Chat",
        "Camille sélectionne OpenAI gpt-6-luna dans le Chat et envoie une question métier réelle.",
        "Camille selects OpenAI gpt-6-luna in Chat and sends a real business prompt.",
        2_400,
      );

      const composer = page.getByTestId("chat-composer-input").first();
      await expect(composer).toBeVisible({ timeout: 10_000 });
      await studio.typeHuman(
        page,
        composer,
        "Résume en deux phrases claires l'intérêt d'un trousseau OS pour protéger les clés API IA.",
      );
      const t0 = Date.now();
      await page.getByTestId("chat-composer-send").first().click();

      const assistantReplies = page.locator(
        '#space-panel-chat article.chat-message[data-assistant="true"]',
      );
      await expect(assistantReplies.last()).toBeVisible({ timeout: 65_000 });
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
      const replyText = ((await assistantReplies.last().innerText()) || "").trim();
      assertNoSecretLeak(replyText, "OpenAI live chat reply");
      expect(replyText.length).toBeGreaterThan(25);
      expect(replyText).not.toMatch(/n’a pas pu être produite|Résultat de génération inconnu/i);
      await humanPause(page, 800);

      await studio.narrate(
        page,
        "Réponse Live Reçue d'OpenAI gpt-6-luna",
        "Live Answer Received from OpenAI gpt-6-luna",
        "OpenAI gpt-6-luna répond en direct dans le Chat avec traçabilité complète des appels.",
        "OpenAI gpt-6-luna responds live in Chat with complete call traceability.",
        3_000,
      );

      // Export Markdown vérifié (fichier .md téléchargé, non vide, 0 secret)
      const exportBtn = page.getByTestId("chat-export-markdown");
      await expect(exportBtn).toBeEnabled({ timeout: 10_000 });
      const [download] = await Promise.all([page.waitForEvent("download"), exportBtn.click()]);
      const exportedFilename = download.suggestedFilename();
      expect(exportedFilename).toMatch(/\.md$/i);
      const exportedPath = await download.path();
      let exportedLength = 0;
      if (exportedPath) {
        const mdContent = readFileSync(exportedPath, "utf8");
        assertNoSecretLeak(mdContent, "OpenAI exported markdown");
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
        "Export Markdown, Persistance F5 & SQLite Sain",
        "Markdown Export, F5 Persistence & Healthy SQLite",
        "L'export Markdown est téléchargé et la conversation survit intacte après F5.",
        "The Markdown export succeeds and the conversation persists intact across F5 reload.",
        2_800,
      );

      const sql = probeLocalSqliteProviders(inst.dataDir);
      expect(sql.integrity_ok).toBe(true);
      expect(sql.provider_profiles_total).toBeGreaterThanOrEqual(1);
      expect(sql.model_calls_total).toBeGreaterThanOrEqual(1);
      expect(sql.replay_workers_active).toBe(0);
      expect(sql.capacity_reservations_held).toBe(0);

      studio.recordProbe({
        action: "provider_cloud_openai_gpt_6_luna_live",
        layer1_front: `OpenAI ${model} : wizard INV-052, trousseau éphémère, StructuredDetailModal, Chat live, export .md & F5`,
        layer2_backend_http_sse: {
          model,
          setProviderProfileStatus: setProf.status,
          probeConnectStatus: probeOut.results.connect?.status ?? 0,
          probeGenerationStatus: probeOut.results.generation_probe?.status ?? 0,
          llmLatencyMs,
          k8sAuthStatusCode,
          k8sCapabilities,
        },
        layer3_external_persistent: {
          sqliteUserVersion: sql.user_version,
          integrityOk: sql.integrity_ok,
          providerProfilesTotal: sql.provider_profiles_total,
          modelCallsTotal: sql.model_calls_total,
          latestProbeOutcome: profDetail.latest_probe_outcome ?? null,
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
        `Film 06 PASS (${profile.campaign}) : OpenAI ${model} 100 % live Zero-Secret (INV-052, trousseau éphémère, sonde, StructuredDetailModal, Chat ${String(llmLatencyMs)} ms, export ${exportedFilename}, F5, SQLite integrity_ok=true, lien K8s vérifié).`,
      ]);
    } finally {
      await inst.cleanup();
    }
  });
});
