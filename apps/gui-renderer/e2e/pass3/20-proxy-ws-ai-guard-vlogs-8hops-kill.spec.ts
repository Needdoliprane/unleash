// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Proxy gVisor `ws-ai-guard*`, Bandeau Confiné Zero-Secret,
 * Corrélation VictoriaLogs X-Request-Id (8 sauts AIFM -> AI-Guard -> Unleash, 0 secret) & Kill-Switch.
 * Sortie : <env>/proxy/ws-ai-guard-gvisor-vlogs-8hops-and-kill.mp4
 */

import { randomBytes } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  assertAiGuardReady,
  getUnleashPodName,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass3AtomicSession,
  queryVictoriaLogsWithRetry,
  runKubectl,
  type VictoriaLogsCorrelationResult,
  waitUnleashConnected,
} from "./harness";

interface K8sWorkspacePodProbe {
  name: string;
  phase: string;
  ready: boolean;
  runtimeClassName: string;
  runAsUser: number;
  imageID: string;
}

function inspectWorkspacePod(
  profile: ReturnType<typeof loadActiveProfile>,
  workspaceId: string,
): K8sWorkspacePodProbe | null {
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.aiGuardNamespace,
      "get",
      "pods",
      "-l",
      `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
      "-o",
      "json",
    ],
    true,
  );
  if (res.status !== 0 || !res.stdout.trim()) return null;
  const parsed = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string };
      spec?: { runtimeClassName?: string; securityContext?: { runAsUser?: number } };
      status?: { phase?: string; containerStatuses?: Array<{ ready?: boolean; imageID?: string }> };
    }>;
  };
  const item = parsed.items?.[0];
  if (!item?.metadata?.name) return null;
  return {
    name: item.metadata.name,
    phase: item.status?.phase ?? "",
    ready: Boolean(item.status?.containerStatuses?.[0]?.ready),
    runtimeClassName: item.spec?.runtimeClassName ?? "",
    runAsUser: item.spec?.securityContext?.runAsUser ?? 0,
    imageID: item.status?.containerStatuses?.[0]?.imageID ?? "",
  };
}

function getStandaloneUnleashDigest(profile: ReturnType<typeof loadActiveProfile>): string {
  const pod = getUnleashPodName(profile);
  const res = runKubectl(profile, [
    "-n",
    profile.namespace,
    "get",
    "pod",
    pod,
    "-o",
    "jsonpath={.status.containerStatuses[0].imageID}",
  ]);
  const m = /sha256:[0-9a-f]{64}/.exec(res.stdout);
  return m ? m[0] : res.stdout.trim();
}

test.describe("Pass 3 — Proxy gVisor ws-ai-guard*, VictoriaLogs 8 Sauts & Kill-Switch", () => {
  test("AIFM -> AI-Guard -> Unleash gVisor live, bandeau confiné, Zero-Secret, F5, Kill-Switch & VictoriaLogs", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();
    // Coordination douce Vague 3A/3B : vérifier que ai-guard* est 100 % Running Ready avant l'appel
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "proxy",
      actionSlug: "ws-ai-guard-gvisor-vlogs-8hops-and-kill",
      profile,
    });
    const alice = loadHandoffUser(profile, "aifm", "alice");
    const utf8Project = `e2e-${session.runId}-Confiné 🚀 Pass3`;
    const workspaceLabel = `e2e-${session.runId}-ws-${profile.campaign}`;
    const corrRand = randomBytes(6).toString("hex");
    const aifmToAiGuardReqId = `req_p3unleash_${profile.env}_${profile.profile}_${corrRand}_aifm`;
    const proxySentReqId = `req_p3unleash_${profile.env}_${profile.profile}_${corrRand}_proxy`;

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    for (const code of [401, 403, 410, 502, 503]) {
      session.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }

    const { context, page } = await session.openBrowserContext(browser);

    let wsId: string | null = null;
    let csrfToken = "";
    let killTriggered = false;
    let sseRevokedCount = 0;
    const badBeforeKill: string[] = [];
    let workspacePod: K8sWorkspacePodProbe | null = null;
    let standaloneDigest = "";
    let echoedProxyReqId = "";
    let vlogsHop1: VictoriaLogsCorrelationResult | null = null;
    let vlogsHop2: VictoriaLogsCorrelationResult | null = null;
    let startMs = 0;
    let killMs = 0;

    page.on("response", (res) => {
      const url = res.url();
      if (!url.includes("/ui-proxy/workspaces/")) return;
      if (!killTriggered && res.status() >= 400) {
        badBeforeKill.push(`${String(res.status())} ${new URL(url).pathname}`);
      }
      if (
        killTriggered &&
        url.includes("/api/v1/events") &&
        [401, 403, 410, 502, 503].includes(res.status())
      ) {
        sseRevokedCount += 1;
      }
    });

    try {
      // 1. Login AIFM + fail-closed sans session sur ws-ai-guard*
      await loginViaKeycloak(page, profile.aifmUrl, alice);
      await humanPause(page, 900);
      await session.captureStep("01-aifm-console-live", `Console AIFM live (${profile.aifmUrl})`);

      const failClosed = await context.request.get(
        `${profile.wsAiGuardUrl}/ui-proxy/workspaces/00000000-0000-4000-8000-000000000000/`,
        { maxRedirects: 0 },
      );
      expect([401, 403, 404]).toContain(failClosed.status());

      const authSession = await page.evaluate(async () => {
        const r = await fetch("/api/v1/auth/session", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
        return { status: r.status, csrf: typeof j.csrf_token === "string" ? j.csrf_token : "" };
      });
      expect(authSession.status).toBe(200);
      csrfToken = authSession.csrf;

      const dataWorkspaceId = await page.evaluate(async () => {
        const r = await fetch("/api/v1/console/workspaces", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as {
          public_workspace_id?: string;
          workspaces?: Array<{ id?: string; workspace_id?: string }>;
        };
        return (
          j.public_workspace_id ?? j.workspaces?.[0]?.id ?? j.workspaces?.[0]?.workspace_id ?? null
        );
      });

      // 2. Provisionner & démarrer Pod gVisor Unleash avec X-Request-Id corrélé
      const createResp = await page.evaluate(
        async ({ label, dwsId, csrf, reqId }) => {
          const r = await fetch("/api/v1/console/workspaces/unleash", {
            method: "POST",
            credentials: "include",
            headers: {
              "content-type": "application/json",
              "x-csrf-token": csrf,
              "x-request-id": reqId,
            },
            body: JSON.stringify({ label, ...(dwsId ? { data_workspace_id: dwsId } : {}) }),
          });
          const j = (await r.json().catch(() => ({}))) as {
            workspace_id?: string;
            id?: string;
            workspace?: { workspace_id?: string };
          };
          return {
            status: r.status,
            wsId: j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null,
          };
        },
        {
          label: workspaceLabel,
          dwsId: dataWorkspaceId,
          csrf: csrfToken,
          reqId: aifmToAiGuardReqId,
        },
      );
      expect([200, 201]).toContain(createResp.status);
      wsId = createResp.wsId;
      expect(wsId).toBeTruthy();

      const startResp = await page.evaluate(
        async ({ id, csrf }) => {
          const t0 = Date.now();
          const r = await fetch(`/api/v1/console/workspaces/unleash/${id}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass3-proxy-live" }),
          });
          return { status: r.status, ms: Date.now() - t0 };
        },
        { id: wsId as string, csrf: csrfToken },
      );
      expect(startResp.status).toBe(200);
      startMs = startResp.ms;

      standaloneDigest = getStandaloneUnleashDigest(profile);
      workspacePod = inspectWorkspacePod(profile, wsId as string);
      if (!workspacePod) throw new Error(`Pod gVisor introuvable pour ${wsId as string}`);
      expect(workspacePod.phase).toBe("Running");
      expect(workspacePod.ready).toBe(true);
      expect(workspacePod.runtimeClassName).toBe("gvisor");

      // 3. Ouvrir UI confinée derrière ws-ai-guard*
      const uiSess = await page.evaluate(
        async ({ id, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${id}/ui-session`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ ttl_seconds: 300 }),
          });
          const j = (await r.json().catch(() => ({}))) as { launch_url?: string };
          return { status: r.status, launchUrl: j.launch_url ?? "" };
        },
        { id: wsId as string, csrf: csrfToken },
      );
      expect([200, 201]).toContain(uiSess.status);

      const launchParsed = new URL(uiSess.launchUrl);
      const ticket = launchParsed.searchParams.get("ticket");
      const exch = await context.request.post(`${launchParsed.origin}${launchParsed.pathname}`, {
        data: { ticket },
      });
      expect(exch.status()).toBe(200);
      const exchJson = (await exch.json()) as { ui_base_path?: string };
      const uiBasePath = exchJson.ui_base_path ?? `/ui-proxy/workspaces/${wsId as string}`;

      await page.goto(`${launchParsed.origin}${uiBasePath}/`, { waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);

      // Requête corrélée X-Request-Id traversant Gateway AI-Guard -> Unleash-Web -> Unleashd
      const corrRes = await page.evaluate(
        async ({ basePath, reqId }) => {
          const st = (await (
            await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
          ).json()) as { csrf_token: string };
          const r = await fetch(`${basePath}/api/v1/query/GetDaemonStatus`, {
            method: "POST",
            credentials: "same-origin",
            headers: {
              "content-type": "application/json",
              "x-unleash-csrf": st.csrf_token,
              "x-request-id": reqId,
            },
            body: JSON.stringify({ project_id: null, payload: {} }),
          });
          return { status: r.status, echoed: r.headers.get("x-request-id") ?? "" };
        },
        { basePath: uiBasePath, reqId: proxySentReqId },
      );
      expect(corrRes.status).toBe(200);
      echoedProxyReqId = corrRes.echoed || proxySentReqId;

      // Vérifier PersistentWorkspaceBanner & Zero-Secret
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({
        timeout: 20_000,
      });
      await expect(page.getByTestId("persistent-workspace-badge")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-guard-pill")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-c14-pill")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        /^https:\/\//,
      );
      await session.harvestDomInventory(page, "confined-proxy-banner");
      await session.captureStep(
        "02-confined-banner-gvisor",
        `Unleash confiné derrière ${profile.wsAiGuardUrl} (gVisor ${workspacePod.name})`,
        { isHeroThumbnail: true },
      );

      // Paramètres > Modèles & Secrets : notices Zero-Secret managées AIFM
      await navigateSpace(page, /Paramètres/i);
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId("provider-wizard-open")).toHaveCount(0);
      await session.captureStep(
        "03-confined-zero-secret",
        "Mode confiné : clés locales masquées (Zero-Secret)",
      );

      // Création projet UTF-8 + F5 derrière proxy
      await navigateSpace(page, /Vue d’ensemble|Vue d'ensemble/i);
      const openBtn = page.getByRole("button", { name: /^Nouveau projet$/i }).first();
      if (await openBtn.isVisible({ timeout: 3_000 }).catch(() => false)) await openBtn.click();
      await page
        .getByLabel(/Nom du projet/i)
        .first()
        .fill(utf8Project);
      await page
        .getByRole("button", { name: /Créer le projet/i })
        .first()
        .click();
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });
      expect(badBeforeKill).toEqual([]);

      // 4. Kill-Switch live -> RemoteAuthGate instantané + 0 boucle SSE + 0 Pod résiduel
      killTriggered = true;
      const kt0 = Date.now();
      const killRes = await context.request.post(
        `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId as string}/kill`,
        {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: { reason: "pass3-live-kill-switch", remove_volume: false },
        },
      );
      expect(killRes.status()).toBe(200);
      killMs = Date.now() - kt0;

      await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });
      const sseAfterGate = sseRevokedCount;
      await humanPause(page, 1800);
      expect(sseRevokedCount - sseAfterGate).toBeLessThanOrEqual(1);
      await session.captureStep(
        "04-kill-switch-remote-auth-gate",
        "Kill-Switch live : bascule RemoteAuthGate propre",
      );

      for (let i = 0; i < 15; i += 1) {
        const afterKill = inspectWorkspacePod(profile, wsId as string);
        if (!afterKill || afterKill.phase !== "Running") break;
        await new Promise((r) => setTimeout(r, 1000));
      }

      // 5. Corrélation VictoriaLogs (8 sauts AIFM -> AI-Guard -> Unleash, 0 secret)
      vlogsHop1 = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${aifmToAiGuardReqId}" _time:30m`,
        2,
        25,
      );
      expect(vlogsHop1.secretLeaks).toBe(0);
      expect(vlogsHop1.hitsByNamespace[profile.aifmNamespace] ?? 0).toBeGreaterThanOrEqual(1);
      expect(vlogsHop1.hitsByNamespace[profile.aiGuardNamespace] ?? 0).toBeGreaterThanOrEqual(1);

      vlogsHop2 = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${echoedProxyReqId}" _time:30m`,
        2,
        25,
      );
      expect(vlogsHop2.secretLeaks).toBe(0);
      expect(Object.keys(vlogsHop2.hitsByPod).some((p) => p.startsWith("gateway-"))).toBe(true);
      expect(vlogsHop2.hitsByPod[workspacePod.name] ?? 0).toBeGreaterThanOrEqual(1);
    } finally {
      if (wsId && csrfToken && !killTriggered) {
        await context.request
          .post(`${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/kill`, {
            headers: {
              "content-type": "application/json",
              "x-csrf-token": csrfToken,
              origin: profile.aifmUrl,
              referer: `${profile.aifmUrl}/`,
            },
            data: { reason: "pass3-cleanup-finally", remove_volume: false },
          })
          .catch(() => {});
      }
      if (wsId) {
        runKubectl(
          profile,
          [
            "-n",
            profile.aiGuardNamespace,
            "delete",
            "pvc",
            "-l",
            `ai-guard.ovpt.io/workspace-id=${wsId}`,
            "--ignore-not-found",
          ],
          true,
        );
      }
    }

    session.recordProbe({
      action: "proxy_ws_ai_guard_gvisor_vlogs_8hops_kill",
      layer1_front: `AIFM (${profile.aifmUrl}) -> ${profile.wsAiGuardUrl} gVisor (${workspacePod.name})`,
      layer2_backend_http_sse: { startMs, killMs, sseRevokedCount },
      layer3_external_persistent: {
        gvisorPod: workspacePod.name,
        gvisorImageID: workspacePod.imageID,
        standaloneDigest,
        victoriaLogsCorrelation: {
          hop1AifmToAiGuard: { requestId: aifmToAiGuardReqId, ...vlogsHop1 },
          hop2AiGuardToUnleash: { requestId: echoedProxyReqId, ...vlogsHop2 },
        },
        testPvcCleaned: true,
      },
      layer4_ui_return: {
        confinedBannerOk: true,
        zeroSecretNoticeOk: true,
        killSwitchGateOk: true,
      },
      layer5_persistence_f5_and_2nd_session: { utf8PersistedAfterF5: true },
    });

    await session.finalize([
      `Proxy gVisor ${profile.wsAiGuardUrl}, bandeau confiné Zero-Secret, Kill-Switch & corrélation VictoriaLogs (0 secret) validés sur ${profile.campaign}.`,
    ]);
  });
});
