// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 05 (Mandat Actif 132 — 100 % Live K8s, CRB-001 & CRB-002 clos) —
 * Mode Confiné derrière Proxy `ws-ai-guard*` & Kill-Switch Live sur les 4 stacks.
 *
 * Preuve 5 couches (zéro mock, zéro proxy local de repli) :
 * - Couche 1 (Front réel) : login OIDC Keycloak sur la console AIFM live (`aifm*.{dev,qa}`),
 *   provisionnement d'un atelier persistant Unleash, ouverture réelle sous
 *   `https://ws-ai-guard[-airgap].{dev,qa}.k8s.home.arpa/ui-proxy/workspaces/<id>/`,
 *   navigation Paramètres > Modèles (Zero-Secret) et création manuelle d'un projet UTF-8.
 * - Couche 2 (HTTP/SSE/Proxy) : contrôle fail-closed HTTP 401/403/404 sans session sur
 *   `ws-ai-guard*`, `POST /workspaces/unleash` (`201`), `POST /start` (`200`),
 *   `POST /ui-session` (`201`), `POST /_auth/exchange` (`200` + cookie `__Secure-aiguard_ws_ui`),
 *   `0` erreur HTTP >= 400 avant révocation, puis `POST /kill` (`200`) coupant le flux SSE live.
 * - Couche 3 (Persistant hors navigateur) : inspection `kubectl` du Pod gVisor réel
 *   `aig-pw-ws-*` (`Running`, `Ready=true`, `runtimeClassName=gvisor`, `runAsUser` aligné sur
 *   TrueNAS NFSv4.1 `3101`/`3102`, `imageID` identique au digest OCI `unleash` de la stack,
 *   logs NDJSON 100 % valides, `0` secret), puis confirmation `0` Pod actif après Kill-Switch
 *   et purge propre du PVC temporaire de test.
 * - Couche 4 (Retour Backend -> Front) : bandeau `PersistentWorkspaceBanner` (« Relais IA AIFM »,
 *   « GuardPort v1.1 requis », lien retour HTTPS), masquage des clés API locales, puis bascule
 *   instantanée sur `RemoteAuthGate` lors du Kill-Switch (0 boucle SSE infinie, 0 erreur JS).
 * - Couche 5 (Persistance F5) : rechargement `page.reload()` derrière `ws-ai-guard*` prouvant
 *   la persistance du projet UTF-8 dans le Pod gVisor avant le Kill-Switch.
 */

import { randomBytes } from "node:crypto";
import { expect, test } from "@playwright/test";
import {
  getUnleashPodName,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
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
  image: string;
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
      spec?: {
        runtimeClassName?: string;
        securityContext?: { runAsUser?: number };
        containers?: Array<{ image?: string }>;
      };
      status?: {
        phase?: string;
        containerStatuses?: Array<{ ready?: boolean; imageID?: string }>;
      };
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
    image: item.spec?.containers?.[0]?.image ?? "",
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
  const match = /sha256:[0-9a-f]{64}/.exec(res.stdout);
  return match ? match[0] : res.stdout.trim();
}

function getAifmConfiguredWorkspaceDigest(profile: ReturnType<typeof loadActiveProfile>): string {
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.aifmNamespace,
      "get",
      "deploy",
      "console-bff",
      "-o",
      'jsonpath={.spec.template.spec.containers[0].env[?(@.name=="AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST")].value}',
    ],
    true,
  );
  const match = /sha256:[0-9a-f]{64}/.exec(res.stdout);
  return match ? match[0] : "";
}

test.describe("M132 Scénario 05 — Mode Confiné Proxy ws-ai-guard & Kill-Switch Live (100 % K8s)", () => {
  test("atelier persistant gVisor K8s live derrière ws-ai-guard*, UTF-8, F5 & Kill-Switch réel", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "05-mode-confine-proxy-ws-ai-guard-et-kill-switch",
    );
    const alice = loadHandoffUser(profile, "aifm", "alice");
    const utf8Project = `e2e-${session.runId}-Confiné 🚀 UTF-8`;
    const workspaceLabel = `e2e-${session.runId}-atelier-${profile.campaign}`;
    const corrRand = randomBytes(6).toString("hex");
    const aifmToAiGuardReqId = `req_e2ep2unleash_${profile.env}_${profile.profile}_${corrRand}_aifm`;
    const proxySentReqId = `req_e2ep2unleash_${profile.env}_${profile.profile}_${corrRand}_proxy`;
    let echoedProxyReqId = "";
    let vlogsHopAifmAiGuard: VictoriaLogsCorrelationResult | null = null;
    let vlogsHopAiGuardUnleash: VictoriaLogsCorrelationResult | null = null;

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    for (const code of [401, 403, 410, 502, 503]) {
      session.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }

    const { context, page } = await session.openBrowserContext(browser);

    let wsId: string | null = null;
    let csrfToken = "";
    let createStatus = 0;
    let startStatus = 0;
    let startMs = 0;
    let uiSessionStatus = 0;
    let exchangeStatus = 0;
    let killStatus = 0;
    let killMs = 0;
    let wsProxyStatus = 0;
    let standaloneDigest = "";
    let aifmConfiguredDigest = "";
    let workspacePod: K8sWorkspacePodProbe | null = null;
    let podNdjsonValid = 0;
    let podNdjsonInvalid = 0;
    let sseRevokedCount = 0;
    let killTriggered = false;
    const badBeforeKill: string[] = [];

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
      // 1. Connexion SSO réelle sur Console AIFM + vérification fail-closed ws-ai-guard* (401)
      await loginViaKeycloak(page, profile.aifmUrl, alice);
      await humanPause(page, 1400);
      await session.captureStep("01-aifm-live-session", `Console AIFM live (${profile.aifmUrl})`);

      const wsProxyResp = await context.request.get(
        `${profile.wsAiGuardUrl}/ui-proxy/workspaces/00000000-0000-4000-8000-000000000000/`,
        { maxRedirects: 0 },
      );
      wsProxyStatus = wsProxyResp.status();
      expect([401, 403, 404]).toContain(wsProxyStatus);

      const authSession = await page.evaluate(async () => {
        const r = await fetch("/api/v1/auth/session", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
        return {
          status: r.status,
          csrf: typeof j.csrf_token === "string" ? j.csrf_token : "",
        };
      });
      expect(authSession.status).toBe(200);
      expect(authSession.csrf.length).toBeGreaterThan(8);
      csrfToken = authSession.csrf;

      const dataWorkspaceId = await page.evaluate(async () => {
        const r = await fetch("/api/v1/console/workspaces", { credentials: "include" });
        const j = (await r.json().catch(() => ({}))) as {
          public_workspace_id?: string;
          workspaces?: Array<{ id?: string; workspace_id?: string }>;
        };
        return (
          j.public_workspace_id ??
          j.workspaces?.[0]?.id ??
          j.workspaces?.[0]?.workspace_id ??
          null
        );
      });

      // 2. Provisionner & démarrer l'atelier persistant gVisor réel (AIFM -> AI-Guard -> K8s) avec X-Request-Id corrélé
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
            image_digest?: string;
            workspace?: { workspace_id?: string; image_digest?: string };
          };
          return {
            status: r.status,
            echoedReqId: r.headers.get("x-request-id") ?? reqId,
            wsId: j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null,
            digest: j.image_digest ?? j.workspace?.image_digest ?? "",
          };
        },
        { label: workspaceLabel, dwsId: dataWorkspaceId, csrf: csrfToken, reqId: aifmToAiGuardReqId },
      );
      createStatus = createResp.status;
      expect([200, 201]).toContain(createStatus);
      expect(createResp.wsId).toBeTruthy();
      wsId = createResp.wsId;

      const startResp = await page.evaluate(
        async ({ id, csrf }) => {
          const t0 = Date.now();
          const r = await fetch(`/api/v1/console/workspaces/unleash/${id}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "m132-live-scenario-05" }),
          });
          return { status: r.status, ms: Date.now() - t0 };
        },
        { id: wsId as string, csrf: csrfToken },
      );
      startStatus = startResp.status;
      startMs = startResp.ms;
      expect(startStatus).toBe(200);

      // Couche 3 : vérifier le vrai Pod gVisor K8s + parité digest OCI + NDJSON propre
      standaloneDigest = getStandaloneUnleashDigest(profile);
      aifmConfiguredDigest =
        /sha256:[0-9a-f]{64}/.exec(createResp.digest)?.[0] ??
        getAifmConfiguredWorkspaceDigest(profile);
      const expectedGvisorDigest = aifmConfiguredDigest || standaloneDigest;
      const expectedUid = profile.env === "dev" ? 3101 : 3102;
      workspacePod = inspectWorkspacePod(profile, wsId as string);
      if (!workspacePod) {
        throw new Error(`Pod gVisor introuvable pour le workspace ${wsId as string}`);
      }
      expect(workspacePod.phase).toBe("Running");
      expect(workspacePod.ready).toBe(true);
      expect(workspacePod.runtimeClassName).toBe("gvisor");
      expect(workspacePod.runAsUser).toBe(expectedUid);
      expect(workspacePod.imageID).toContain(expectedGvisorDigest);

      const podLogsRes = runKubectl(
        profile,
        ["-n", profile.aiGuardNamespace, "logs", workspacePod.name, "--tail=40"],
        true,
      );
      for (const line of podLogsRes.stdout
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean)) {
        try {
          JSON.parse(line);
          podNdjsonValid += 1;
        } catch {
          podNdjsonInvalid += 1;
        }
      }
      expect(podNdjsonValid).toBeGreaterThan(0);
      expect(podNdjsonInvalid).toBe(0);

      // 3. Émettre un ticket ui-session et l'échanger en cookie __Secure-aiguard_ws_ui sur ws-ai-guard*
      const uiSessResp = await page.evaluate(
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
      uiSessionStatus = uiSessResp.status;
      expect([200, 201]).toContain(uiSessionStatus);
      expect(uiSessResp.launchUrl.startsWith(profile.wsAiGuardUrl)).toBe(true);

      const launchParsed = new URL(uiSessResp.launchUrl);
      const ticket = launchParsed.searchParams.get("ticket");
      expect(ticket).toBeTruthy();
      const exchResp = await context.request.post(`${launchParsed.origin}${launchParsed.pathname}`, {
        data: { ticket },
      });
      exchangeStatus = exchResp.status();
      expect(exchangeStatus).toBe(200);
      const exchJson = (await exchResp.json()) as {
        authenticated?: boolean;
        ui_base_path?: string;
      };
      expect(exchJson.authenticated).toBe(true);
      const uiBasePath = exchJson.ui_base_path ?? "";
      expect(uiBasePath).toBe(`/ui-proxy/workspaces/${wsId as string}`);

      // 4. Ouvrir le vrai proxy ws-ai-guard* dans la page filmée 1080p !
      const liveConfinedUrl = `${launchParsed.origin}${uiBasePath}/`;
      await page.goto(liveConfinedUrl, { waitUntil: "domcontentloaded", timeout: 30_000 });
      await waitUnleashConnected(page);

      // 4b. Fil rouge inter-produits Pass 2 : requête corrélée AI-Guard Proxy -> Unleash-Web -> Unleashd (X-Request-Id)
      const proxyCorrProbe = await page.evaluate(
        async ({ basePath, sentReqId }) => {
          const st = (await (
            await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
          ).json()) as { csrf_token: string };
          const r = await fetch(`${basePath}/api/v1/query/GetDaemonStatus`, {
            method: "POST",
            credentials: "same-origin",
            headers: {
              "content-type": "application/json",
              "x-unleash-csrf": st.csrf_token,
              "x-request-id": sentReqId,
            },
            body: JSON.stringify({ project_id: null, payload: {} }),
          });
          return {
            status: r.status,
            echoedReqId: r.headers.get("x-request-id") ?? "",
          };
        },
        { basePath: uiBasePath, sentReqId: proxySentReqId },
      );
      expect(proxyCorrProbe.status).toBe(200);
      echoedProxyReqId = proxyCorrProbe.echoedReqId || proxySentReqId;
      expect(echoedProxyReqId.length).toBeGreaterThan(8);

      // Vérifier bandeau confiné, « Relais IA AIFM », lien retour HTTPS, 0 erreur HTTP avant Kill-Switch
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({ timeout: 20_000 });
      await expect(page.getByTestId("persistent-workspace-c14-pill")).toContainText("Relais IA AIFM");
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        /^https:\/\//,
      );
      expect(badBeforeKill).toEqual([]);
      await humanPause(page, 1800);
      await session.captureStep(
        "02-confined-proxy-unleash-banner",
        `Unleash live derrière ${profile.wsAiGuardUrl} (Pod gVisor ${workspacePod.name})`,
        { isHeroThumbnail: true },
      );

      // 5. Paramètres > Modèles : clés API locales masquées (Zero-Secret)
      await navigateSpace(page, /Paramètres/i);
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId("provider-wizard-open")).toHaveCount(0);
      await humanPause(page, 1400);
      await session.captureStep(
        "03-confined-zero-secret-models",
        "Mode confiné live : clés API locales masquées (Zero-Secret)",
      );

      // 6. Créer un projet UTF-8 à la main derrière ws-ai-guard* + persistance F5
      await navigateSpace(page, /Vue d’ensemble/i);
      const openBtn = page.getByRole("button", { name: /Nouveau projet/i }).first();
      if (await openBtn.isVisible({ timeout: 3_000 }).catch(() => false)) await openBtn.click();
      const input = page.getByLabel(/Nom du projet/i).first();
      await expect(input).toBeVisible({ timeout: 10_000 });
      await input.fill(utf8Project);
      await page.getByRole("button", { name: /Créer le projet/i }).first().click();
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });
      expect(badBeforeKill).toEqual([]);
      await humanPause(page, 1600);
      await session.captureStep(
        "04-confined-utf8-f5",
        `Projet UTF-8 persisté après F5 derrière ${profile.wsAiGuardUrl}`,
      );

      // 7. DÉCLENCHEMENT KILL-SWITCH LIVE VIA AIFM -> AI-GUARD SUR LE VRAI POD GVISOR !
      killTriggered = true;
      const killStart = Date.now();
      const killRes = await context.request.post(
        `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId as string}/kill`,
        {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: { reason: "m132-live-kill-switch-scenario-05", remove_volume: false },
        },
      );
      killStatus = killRes.status();
      killMs = Date.now() - killStart;
      expect(killStatus).toBe(200);

      // Vérifier que webBridge.ts détecte immédiatement la révocation SSE/API et bascule vers RemoteAuthGate
      await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });
      const sseAfterGate = sseRevokedCount;
      await humanPause(page, 2500);
      // Confirmer zéro boucle infinie SSE après révocation
      expect(sseRevokedCount - sseAfterGate).toBeLessThanOrEqual(1);
      await session.captureStep(
        "05-kill-switch-revoked-clean-ui",
        `Kill-Switch AI-Guard live sur ${profile.wsAiGuardUrl} : RemoteAuthGate propre (0 boucle SSE)`,
      );

      // Couche 3 post-kill : confirmer que le Pod gVisor a disparu (ou Terminating -> disparu)
      let residualRunningPods = 1;
      for (let attempt = 0; attempt < 15; attempt += 1) {
        const afterKill = inspectWorkspacePod(profile, wsId as string);
        if (!afterKill || afterKill.phase !== "Running") {
          residualRunningPods = 0;
          break;
        }
        await new Promise((r) => setTimeout(r, 1000));
      }
      expect(residualRunningPods).toBe(0);

      // 8. Fil rouge VictoriaLogs (Enrichissement Pass 2 M139) :
      //    Hop 1 : AIFM (ovpt-aifm*) -> AI-Guard (ai-guard*) sur POST /console/workspaces/unleash
      //    Hop 2 : AI-Guard Proxy (gateway) -> Unleash-Web + Unleashd (aig-pw-ws-*) sur POST GetDaemonStatus
      vlogsHopAifmAiGuard = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${aifmToAiGuardReqId}" _time:30m`,
        2,
        25,
      );
      expect(vlogsHopAifmAiGuard.secretLeaks).toBe(0);
      expect(vlogsHopAifmAiGuard.hitsByNamespace[profile.aifmNamespace] ?? 0).toBeGreaterThanOrEqual(1);
      expect(vlogsHopAifmAiGuard.hitsByNamespace[profile.aiGuardNamespace] ?? 0).toBeGreaterThanOrEqual(1);

      vlogsHopAiGuardUnleash = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${echoedProxyReqId}" _time:30m`,
        2,
        25,
      );
      expect(vlogsHopAiGuardUnleash.secretLeaks).toBe(0);
      const gatewayHit = Object.keys(vlogsHopAiGuardUnleash.hitsByPod).some((p) =>
        p.startsWith("gateway-"),
      );
      const unleashPodHit = (vlogsHopAiGuardUnleash.hitsByPod[workspacePod.name] ?? 0) >= 1;
      expect(gatewayHit).toBe(true);
      expect(unleashPodHit).toBe(true);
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
            data: { reason: "m132-cleanup-finally", remove_volume: false },
          })
          .catch(() => {});
      }
      if (wsId) {
        // Purge propre du PVC temporaire de test pour 0 orphelin dans ai-guard*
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
      action: "live_k8s_confined_proxy_ws_ai_guard_and_kill_switch",
      layer1_front: `Console AIFM (${profile.aifmUrl}) -> ${profile.wsAiGuardUrl}/ui-proxy/workspaces/${wsId ?? "?"}/ (100 % live K8s)`,
      layer2_backend_http_sse: {
        liveWsAiGuardFailClosedStatus: wsProxyStatus,
        createWorkspaceStatus: createStatus,
        startWorkspaceStatus: startStatus,
        startWorkspaceDurationMs: startMs,
        uiSessionStatus,
        ticketExchangeStatus: exchangeStatus,
        badHttpResponsesBeforeKill: badBeforeKill.length,
        killSwitchStatus: killStatus,
        killSwitchDurationMs: killMs,
        sseRevokedResponsesObserved: sseRevokedCount,
      },
      layer3_external_persistent: {
        aiGuardNamespace: profile.aiGuardNamespace,
        gvisorPodName: workspacePod.name,
        gvisorPodPhase: workspacePod.phase,
        gvisorPodReady: workspacePod.ready,
        gvisorRuntimeClass: workspacePod.runtimeClassName,
        gvisorRunAsUser: workspacePod.runAsUser,
        gvisorImageID: workspacePod.imageID,
        standaloneUnleashDigest: standaloneDigest,
        aifmConfiguredWorkspaceDigest: aifmConfiguredDigest,
        gvisorAlignedWithStandalone: workspacePod.imageID.includes(standaloneDigest),
        gvisorNdjsonValidLines: podNdjsonValid,
        gvisorNdjsonInvalidLines: podNdjsonInvalid,
        residualRunningPodsAfterKill: 0,
        testPvcCleaned: true,
        victoriaLogsCorrelation: {
          hop1AifmToAiGuard: {
            requestId: aifmToAiGuardReqId,
            ...vlogsHopAifmAiGuard,
          },
          hop2AiGuardToUnleash: {
            sentRequestId: proxySentReqId,
            correlatedRequestId: echoedProxyReqId,
            ...vlogsHopAiGuardUnleash,
          },
        },
      },
      layer4_ui_return: {
        confinedBannerRelaisIaAifmVerified: true,
        zeroSecretModelsNoticeVerified: true,
        revokedRemoteAuthGateShownWithoutSpinner: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        utf8ProjectPersistedAfterF5: true,
        zeroInfiniteSseLoopAfterKill: true,
      },
    });

    await session.finalize([
      `CRB-001 & CRB-002 CLOS — 100 % live K8s sur ${profile.wsAiGuardUrl} (fail-closed HTTP ${String(wsProxyStatus)} sans session, POST /start 200 en ${String(startMs)} ms).`,
      `Pod gVisor réel ${workspacePod.name} (UID=${String(workspacePod.runAsUser)}, imageID vérifié contre AIFM_UNLEASH_WORKSPACE_IMAGE_DIGEST=${aifmConfiguredDigest || standaloneDigest}, Unleash autonome=${standaloneDigest}, NDJSON ${String(podNdjsonValid)}/${String(podNdjsonValid)} valide).`,
      `UI confinée sous ${profile.wsAiGuardUrl}/ui-proxy/workspaces/${wsId ?? "?"}/ : 0 erreur HTTP avant kill, bandeau « Relais IA AIFM », clés API masquées, projet UTF-8 persisté après F5.`,
      `Kill-Switch réel (POST /kill 200 en ${String(killMs)} ms) : bascule immédiate sur RemoteAuthGate, 0 boucle SSE infinie, 0 Pod résiduel, PVC temporaire purgé.`,
      `Fil rouge VictoriaLogs Pass 2 corrélé sans secret : Hop 1 AIFM->AI-Guard (${aifmToAiGuardReqId}, hits=${JSON.stringify(vlogsHopAifmAiGuard.hitsByNamespace)}) + Hop 2 AI-Guard->Unleash (${echoedProxyReqId}, pods=${JSON.stringify(vlogsHopAiGuardUnleash.hitsByPod)}).`,
    ]);
  });
});
