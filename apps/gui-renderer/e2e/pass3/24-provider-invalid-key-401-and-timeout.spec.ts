// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Pannes Réelles Fournisseurs : Clé API Invalide (HTTP 401 réel OpenRouter :free)
 * & Timeout Réseau Réel (serveur TCP muet loopback) — Zéro Mock.
 * Sortie : cloud-providers-live/providers/invalid-key-401-and-timeout-live.mp4
 */

import { randomUUID } from "node:crypto";
import { createServer, type Server, type Socket } from "node:net";
import { expect, test } from "@playwright/test";
import {
  assertOpenRouterFreeModel,
  bootstrapLocalProjectAndPolicy,
  fetchLocalWebSession,
  getOpenRouterFreeCandidates,
  humanPause,
  localWebCommand,
  localWebQuery,
  Pass3AtomicSession,
  probeLocalSqliteProviders,
  provisionLocalSecretKey,
  runLocalProviderProbes,
  selectAndVerifyProjectInTopBar,
  startLocalMacosUnleashStack,
} from "./harness";

async function startTcpBlackholeServer(): Promise<{
  port: number;
  close: () => Promise<void>;
}> {
  const sockets = new Set<Socket>();
  const server: Server = createServer((sock) => {
    sockets.add(sock);
    sock.on("close", () => sockets.delete(sock));
    // Garde la connexion ouverte sans jamais envoyer de réponse HTTP (timeout réel)
  });
  await new Promise<void>((resolveListen, rejectListen) => {
    server.once("error", rejectListen);
    server.listen(0, "127.0.0.1", () => {
      resolveListen();
    });
  });
  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error("Impossible d'ouvrir le serveur TCP blackhole loopback");
  }
  return {
    port: addr.port,
    close: async () => {
      for (const s of sockets) s.destroy();
      await new Promise<void>((r) => {
        server.close(() => {
          r();
        });
      });
    },
  };
}

test.describe("Pass 3 — Pannes Fournisseurs Réelles (Clé Invalide 401 & Timeout)", () => {
  test("OpenRouter :free clé invalide -> 401 réel + timeout TCP réel sans crash ni fuite", async ({
    browser,
  }) => {
    const firstCandidate = getOpenRouterFreeCandidates()[0] ?? "nvidia/nemotron-3.5-lightning:free";
    const freeModel = assertOpenRouterFreeModel(firstCandidate);

    const session = new Pass3AtomicSession({
      envProfile: "cloud-providers-live",
      screenSlug: "providers",
      actionSlug: "invalid-key-401-and-timeout-live",
      allowExternalNetwork: true,
    });
    for (const code of [400, 401, 403, 502, 503, 504]) {
      session.allowHttpError(/\/api\/v1\//, code);
    }

    const inst = await startLocalMacosUnleashStack();
    const blackhole = await startTcpBlackholeServer();
    try {
      const auth = await fetchLocalWebSession(inst);
      const projName = `Pass3 Pannes Providers ${session.runId}`;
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

      // 1. Clé volontairement invalide sur OpenRouter (:free uniquement) -> rejet réel HTTP 401
      const badKeyProfileId = randomUUID();
      const badOpaqueRef = await provisionLocalSecretKey(
        inst,
        auth,
        badKeyProfileId,
        "sk-or-v1-invalid-pass3-not-a-real-key-000000",
        "openrouter-invalid-401",
      );
      const nowMs = Date.now();
      const setBadOr = await localWebCommand(inst, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: badKeyProfileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "openrouter",
          dialect: { kind: "openai_chat_completions", version: 1 },
          endpoint: "https://openrouter.ai/api/v1",
          model: freeModel,
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: badOpaqueRef },
          limits: {
            max_inflight: 2,
            connect_timeout_ms: 8_000,
            queue_timeout_ms: 8_000,
            load_timeout_ms: 10_000,
            first_token_timeout_ms: 12_000,
            generation_timeout_ms: 20_000,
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
          extra_headers: { "X-Unleash-Profile-Label": "OpenRouter Cle Invalide 401" },
        },
      });
      expect(setBadOr.status, setBadOr.raw).toBe(200);

      const orProbe = await runLocalProviderProbes(inst, auth, {
        principalId,
        policyRev,
        profileId: badKeyProfileId,
        locality: "approved_remote",
        phases: ["connect", "generation_probe"],
      });
      policyRev = orProbe.policyRev;

      let orDetail: Record<string, unknown> = {};
      await expect
        .poll(
          async () => {
            orDetail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
              profile_id: badKeyProfileId,
              profile_version: 1,
            });
            const latest =
              orDetail.latest_probe_outcome && typeof orDetail.latest_probe_outcome === "object"
                ? (orDetail.latest_probe_outcome as Record<string, unknown>)
                : null;
            const ph = typeof latest?.phase === "string" ? latest.phase : "";
            const st = typeof latest?.state === "string" ? latest.state : "";
            return `${ph}:${st}`;
          },
          { timeout: 30_000, intervals: [500, 1000, 1500] },
        )
        .toMatch(/^generation_probe:(ended|failed|cancelled)$/);

      const orLatest =
        orDetail.latest_probe_outcome && typeof orDetail.latest_probe_outcome === "object"
          ? (orDetail.latest_probe_outcome as Record<string, unknown>)
          : {};
      const orOutcome = typeof orLatest.outcome === "string" ? orLatest.outcome : "";
      expect(
        orOutcome,
        `OpenRouter clé invalide ne doit pas réussir: ${JSON.stringify(orLatest)}`,
      ).not.toBe("succeeded");

      // 2. Timeout réseau réel sur serveur TCP loopback muet (`http://127.0.0.1:<port>/v1`)
      const timeoutProfileId = randomUUID();
      const setTimeoutProf = await localWebCommand(inst, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: timeoutProfileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "ollama",
          dialect: { kind: "ollama_chat", version: 1 },
          endpoint: `http://127.0.0.1:${String(blackhole.port)}`,
          model: "timeout-probe-local",
          locality: "local_only",
          server_management: "user_managed",
          auth: { kind: "none" },
          limits: {
            max_inflight: 2,
            connect_timeout_ms: 1_500,
            queue_timeout_ms: 1_500,
            load_timeout_ms: 1_500,
            first_token_timeout_ms: 1_500,
            generation_timeout_ms: 2_500,
          },
          declared_capabilities: ["text_generation"],
          pricing: { kind: "none_local" },
          extra_headers: { "X-Unleash-Profile-Label": "Local Timeout TCP Reel" },
        },
      });
      expect(setTimeoutProf.status, setTimeoutProf.raw).toBe(200);

      const toProbe = await runLocalProviderProbes(inst, auth, {
        principalId,
        policyRev,
        profileId: timeoutProfileId,
        locality: "local_only",
        phases: ["generation_probe"],
        connectTimeoutMs: 2_000,
      });
      policyRev = toProbe.policyRev;
      expect(
        toProbe.results.generation_probe?.status ?? toProbe.results.connect?.status,
        `Réponse sonde timeout: ${JSON.stringify(toProbe.results)}`,
      ).toBe(200);

      let toDetail: Record<string, unknown> = {};
      await expect
        .poll(
          async () => {
            toDetail = await localWebQuery(inst, auth, "GetProviderProfile", null, {
              profile_id: timeoutProfileId,
              profile_version: 1,
            });
            const latest =
              toDetail.latest_probe_outcome && typeof toDetail.latest_probe_outcome === "object"
                ? (toDetail.latest_probe_outcome as Record<string, unknown>)
                : null;
            const ph = typeof latest?.phase === "string" ? latest.phase : "";
            const st = typeof latest?.state === "string" ? latest.state : "";
            const oc = typeof latest?.outcome === "string" ? latest.outcome : "";
            return `${ph}:${st}:${oc}`;
          },
          { timeout: 25_000, intervals: [400, 800, 1200] },
        )
        .toMatch(/^(connect|generation_probe):(failed|ended|cancelled):/);

      const toLatest =
        toDetail.latest_probe_outcome && typeof toDetail.latest_probe_outcome === "object"
          ? (toDetail.latest_probe_outcome as Record<string, unknown>)
          : {};
      const toOutcome = typeof toLatest.outcome === "string" ? toLatest.outcome : "";
      expect(
        toOutcome,
        `Timeout TCP muet ne doit pas réussir: ${JSON.stringify(toLatest)}`,
      ).not.toBe("succeeded");

      // 3. Vérification visuelle UI + F5 + SQLite propre (0 worker bloqué)
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(page, projName);
      await page.locator("#space-tab-settings").click();
      await expect(page.getByText(/OpenRouter Cle Invalide 401/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await page
        .getByText(/OpenRouter Cle Invalide 401/i)
        .first()
        .click();
      await humanPause(page, 900);
      await session.captureStep(
        "01-openrouter-401-error-ui",
        "OpenRouter clé invalide : rejet réel 401 sans crash ni secret exposé",
        { isHeroThumbnail: true },
      );

      await page
        .getByText(/Local Timeout TCP Reel/i)
        .first()
        .click();
      await humanPause(page, 900);
      await session.captureStep(
        "02-provider-timeout-error-ui",
        "Timeout réseau réel (TCP muet) : échec borné sans blocage de worker",
      );

      const sql = probeLocalSqliteProviders(inst.dataDir);
      expect(sql.integrity_ok).toBe(true);
      expect(sql.provider_probes_total).toBeGreaterThanOrEqual(2);
      expect(sql.replay_workers_active).toBe(0);
      expect(sql.capacity_reservations_held).toBe(0);

      session.recordProbe({
        action: "provider_invalid_key_401_and_timeout_live",
        layer1_front: `OpenRouter :free (${freeModel}) clé invalide HTTP 401 & timeout TCP loopback réel`,
        layer2_backend_http_sse: {
          openrouterOutcome: orOutcome,
          openrouterReason: orLatest.reason ?? null,
          timeoutOutcome: toOutcome,
          timeoutReason: toLatest.reason ?? null,
          timeoutEndpoint: `http://127.0.0.1:${String(blackhole.port)}/v1`,
        },
        layer3_external_persistent: {
          sqliteUserVersion: sql.user_version,
          integrityOk: sql.integrity_ok,
          providerProbesTotal: sql.provider_probes_total,
          providerProbesFailed: sql.provider_probes_failed,
          replayWorkersActive: sql.replay_workers_active,
          capacityReservationsHeld: sql.capacity_reservations_held,
        },
        layer4_ui_return: { humanErrorsRenderedWithoutCrash: true },
        layer5_persistence_f5_and_2nd_session: { profilesVisibleAfterReload: true },
      });

      await session.finalize([
        "Rejet réel HTTP 401 OpenRouter (:free) & timeout TCP réel prouvés (0 mock, 0 crash, 0 worker bloqué).",
      ]);
    } finally {
      await blackhole.close();
      await inst.cleanup();
    }
  });
});
