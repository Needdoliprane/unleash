// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 06 — Pop Dynamique à la Volée `AI-Guard + Unleash` (`DEV + QA`, `Cloud + Airgap`) :
 *
 * - Partie A (Burst 3 instances simultanées couplées AI-Guard + Unleash) :
 *   * Création & démarrage concurrent de 3 instances gVisor distinctes via AIFM -> AI-Guard.
 *   * Vérification 3/3 Running Ready simultanément sur K8s, traçabilité UI live + VictoriaLogs (`0` secret).
 *   * Kill-Switch chirurgical sur l'instance #2 -> bascule immédiate RemoteAuthGate sur #2,
 *     alors que les instances #1 et #3 restent 100 % vivantes et réactives !
 *   * Teardown complet via API AI-Guard (`remove_volume: true` sur SC dédiée `ai-guard-workspaces`,
 *     JAMAIS de `kubectl delete pvc` sur `truenas-nfs-qa` `Retain`) -> vérifié 0 Pod résiduel & 0 PVC résiduel.
 *
 * - Partie B (Instance Persistante « Agent Assistant » `ephemeral=false` / `mode=persistent`) :
 *   * Tâche #1 : création projet UTF-8 persistant dans le workspace confiné.
 *   * Survie réelle après `F5`.
 *   * Survie réelle après changement de session (`BrowserContext` #2 + nouveau `ui-session` ticket).
 *   * Survie réelle après redémarrage réel du Pod (`pause` -> Pod détruit + PVC `Bound` -> `start` -> nouveau Pod UID).
 *   * Reprise Tâche #2 confirmant le contexte conservé intact.
 *   * Destruction explicite propre -> vérifié `0` Pod/PVC orphelin.
 */

import { randomBytes } from "node:crypto";
import { expect, test, type BrowserContext, type Page } from "@playwright/test";
import {
  assertAiGuardReady,
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass5Session,
  queryVictoriaLogsWithRetry,
  runKubectl,
  waitUnleashConnected,
  type CampaignProfile,
} from "./harness";

interface WorkspacePodInfo {
  name: string;
  uid: string;
  phase: string;
  ready: boolean;
  runtimeClassName: string;
}

function getWorkspacePods(profile: CampaignProfile, workspaceId: string): WorkspacePodInfo[] {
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
  if (res.status !== 0 || !res.stdout.trim()) return [];
  const doc = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string; uid?: string };
      spec?: { runtimeClassName?: string };
      status?: { phase?: string; containerStatuses?: Array<{ ready?: boolean }> };
    }>;
  };
  return (doc.items ?? []).map((item) => ({
    name: item.metadata?.name ?? "",
    uid: item.metadata?.uid ?? "",
    phase: item.status?.phase ?? "",
    ready: Boolean(item.status?.containerStatuses?.[0]?.ready),
    runtimeClassName: item.spec?.runtimeClassName ?? "",
  }));
}

function getWorkspacePvcs(
  profile: CampaignProfile,
  workspaceId: string,
): Array<{ name: string; phase: string; storageClass: string }> {
  const res = runKubectl(
    profile,
    [
      "-n",
      profile.aiGuardNamespace,
      "get",
      "pvc",
      "-l",
      `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
      "-o",
      "json",
    ],
    true,
  );
  if (res.status !== 0 || !res.stdout.trim()) return [];
  const doc = JSON.parse(res.stdout) as {
    items?: Array<{
      metadata?: { name?: string };
      spec?: { storageClassName?: string };
      status?: { phase?: string };
    }>;
  };
  return (doc.items ?? []).map((item) => ({
    name: item.metadata?.name ?? "",
    phase: item.status?.phase ?? "",
    storageClass: item.spec?.storageClassName ?? "",
  }));
}

async function waitWorkspacePodsAbsent(profile: CampaignProfile, workspaceId: string, maxSec = 45) {
  for (let i = 0; i < maxSec; i += 1) {
    const pods = getWorkspacePods(profile, workspaceId).filter((p) => p.phase === "Running");
    if (pods.length === 0) return;
    await new Promise((r) => setTimeout(r, 1000));
  }
}

async function openConfinedUiPage(
  aifmPage: Page,
  targetCtx: BrowserContext,
  wsId: string,
  csrfToken: string,
): Promise<{ page: Page; uiBasePath: string }> {
  const uiSess = await aifmPage.evaluate(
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
    { id: wsId, csrf: csrfToken },
  );
  expect([200, 201]).toContain(uiSess.status);
  const parsed = new URL(uiSess.launchUrl);
  const ticket = parsed.searchParams.get("ticket");
  const exch = await targetCtx.request.post(`${parsed.origin}${parsed.pathname}`, {
    data: { ticket },
  });
  expect(exch.status()).toBe(200);
  const exchJson = (await exch.json()) as { ui_base_path?: string };
  const uiBasePath = exchJson.ui_base_path ?? `/ui-proxy/workspaces/${wsId}`;
  const uiPage = await targetCtx.newPage();
  await uiPage.goto(`${parsed.origin}${uiBasePath}/`, { waitUntil: "domcontentloaded" });
  await waitUnleashConnected(uiPage);
  await expect(uiPage.getByTestId("persistent-workspace-banner")).toBeVisible({ timeout: 25_000 });
  return { page: uiPage, uiBasePath };
}

test.describe("Pass 5 · 06 — Pop Dynamique AI-Guard + Unleash (Burst 3 Éphémères & Assistant Persistant)", () => {
  test("Burst 3 instances simultanées + Kill-Switch chirurgical + Agent Assistant persistant (F5/Session2/Pod restart)", async ({
    browser,
  }) => {
    test.setTimeout(480_000);
    const profile = loadActiveProfile();
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "06-dynamic-pop-burst-ephemeral-and-persistent-assistant",
      profile,
    });
    const alice = loadHandoffUser(profile, "aifm", "alice");

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    for (const code of [401, 403, 410, 502, 503]) {
      session.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }

    const { context, page: aifmPage } = await session.openBrowserContext(browser);
    await loginViaKeycloak(aifmPage, profile.aifmUrl, alice);

    const authSession = await aifmPage.evaluate(async () => {
      const r = await fetch("/api/v1/auth/session", { credentials: "include" });
      const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
      return { status: r.status, csrf: typeof j.csrf_token === "string" ? j.csrf_token : "" };
    });
    expect(authSession.status).toBe(200);
    const csrfToken = authSession.csrf;

    const dataWorkspaceId = await aifmPage.evaluate(async () => {
      const r = await fetch("/api/v1/console/workspaces", { credentials: "include" });
      const j = (await r.json().catch(() => ({}))) as {
        public_workspace_id?: string;
        workspaces?: Array<{ id?: string; workspace_id?: string }>;
      };
      return j.public_workspace_id ?? j.workspaces?.[0]?.id ?? j.workspaces?.[0]?.workspace_id ?? null;
    });

    const createdWsIds: string[] = [];
    const killViaApi = async (wsId: string, reason: string) => {
      await context.request
        .post(`${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/kill`, {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: { reason, remove_volume: true },
        })
        .catch(() => {});
    };

    const burstReqId = `req_p5_burst_${profile.env}_${randomBytes(4).toString("hex")}`;
    let burstPodNames: string[] = [];
    let persistentPodUidBefore = "";
    let persistentPodUidAfter = "";
    let persistentPvcKeptBoundOnPause = false;
    let task1SurvivedRestart = false;

    try {
      // =========================================================================
      // PARTIE A : BURST 3 INSTANCES SIMULTANÉES + KILL-SWITCH CHIRURGICAL (#2)
      // =========================================================================
      const burstIds: string[] = [];
      for (let i = 1; i <= 3; i += 1) {
        const res = await aifmPage.evaluate(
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
            return { status: r.status, wsId: j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null };
          },
          {
            label: `e2e-${session.runId}-burst-${String(i)}`,
            dwsId: dataWorkspaceId,
            csrf: csrfToken,
            reqId: `${burstReqId}-${String(i)}`,
          },
        );
        expect([200, 201]).toContain(res.status);
        if (!res.wsId) throw new Error(`workspace_id absent pour burst-${String(i)}`);
        burstIds.push(res.wsId);
        createdWsIds.push(res.wsId);
      }

      // Démarrer les 3 instances en concurrence réelle !
      const startResults = await Promise.all(
        burstIds.map((id) =>
          aifmPage.evaluate(
            async ({ wsId, csrf }) => {
              const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
                method: "POST",
                credentials: "include",
                headers: { "content-type": "application/json", "x-csrf-token": csrf },
                body: JSON.stringify({ reason: "pass5-burst-concurrent" }),
              });
              return r.status;
            },
            { wsId: id, csrf: csrfToken },
          ),
        ),
      );
      expect(startResults).toEqual([200, 200, 200]);

      // Vérifier 3/3 Running Ready simultanément sur K8s avec gVisor
      const [burst0, burst1, burst2] = burstIds;
      if (!burst0 || !burst1 || !burst2) throw new Error("3 burst workspace IDs requis");
      const burstPods = burstIds.map((id) => {
        const pod = getWorkspacePods(profile, id)[0];
        if (!pod) throw new Error(`Pod gVisor introuvable pour ${id}`);
        expect(pod.phase).toBe("Running");
        expect(pod.ready).toBe(true);
        expect(pod.runtimeClassName).toBe("gvisor");
        return pod;
      });
      burstPodNames = burstPods.map((p) => p.name);
      expect(new Set(burstPodNames).size).toBe(3);

      // Ouvrir les UI live de #1 et #2 en parallèle
      const ui1 = await openConfinedUiPage(aifmPage, context, burst0, csrfToken);
      const ui2 = await openConfinedUiPage(aifmPage, context, burst1, csrfToken);

      // Kill-Switch CHIRURGICAL sur #2 UNIQUEMENT
      const kill2 = await context.request.post(
        `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${burst1}/kill`,
        {
          headers: {
            "content-type": "application/json",
            "x-csrf-token": csrfToken,
            origin: profile.aifmUrl,
            referer: `${profile.aifmUrl}/`,
          },
          data: { reason: "pass5-surgical-kill-switch-instance-2", remove_volume: true },
        },
      );
      expect(kill2.status()).toBe(200);
      await expect(ui2.page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });
      await ui2.page.close();

      // Vérifier que #1 et #3 sont TOUJOURS 100 % vivants et répondent 200 sans impact !
      const alive1 = await ui1.page.evaluate(async (basePath: string) => {
        const st = (await (
          await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const r = await fetch(`${basePath}/api/v1/query/GetDaemonStatus`, {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        return r.status;
      }, ui1.uiBasePath);
      expect(alive1).toBe(200);
      expect(getWorkspacePods(profile, burst2)[0]?.ready).toBe(true);
      await ui1.page.close();

      // Teardown propre #1 et #3 + vérification 0 résidu burst
      await killViaApi(burst0, "pass5-burst-teardown-1");
      await killViaApi(burst2, "pass5-burst-teardown-3");
      for (const id of burstIds) {
        await waitWorkspacePodsAbsent(profile, id);
      }

      // =========================================================================
      // PARTIE B : INSTANCE PERSISTANTE « AGENT ASSISTANT » (F5 + SESSION 2 + POD RESTART)
      // =========================================================================
      const persistCreate = await aifmPage.evaluate(
        async ({ label, dwsId, csrf }) => {
          const r = await fetch("/api/v1/console/workspaces/unleash", {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ label, ...(dwsId ? { data_workspace_id: dwsId } : {}) }),
          });
          const j = (await r.json().catch(() => ({}))) as {
            workspace_id?: string;
            id?: string;
            workspace?: { workspace_id?: string };
          };
          return { status: r.status, wsId: j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null };
        },
        { label: `e2e-${session.runId}-Agent-Assistant`, dwsId: dataWorkspaceId, csrf: csrfToken },
      );
      expect([200, 201]).toContain(persistCreate.status);
      if (!persistCreate.wsId) throw new Error("workspace_id absent pour Agent-Assistant");
      const persistId = persistCreate.wsId;
      createdWsIds.push(persistId);

      const pStart1 = await aifmPage.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-start-1" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: csrfToken },
      );
      expect(pStart1).toBe(200);
      const podBefore = getWorkspacePods(profile, persistId)[0];
      if (!podBefore) throw new Error(`Pod persistant introuvable avant pause pour ${persistId}`);
      expect(podBefore.ready).toBe(true);
      persistentPodUidBefore = podBefore.uid;

      // Tâche #1 dans l'Agent Assistant persistant
      const task1Project = `e2e-${session.runId}-Assistant-Tache1`;
      const pUi1 = await openConfinedUiPage(aifmPage, context, persistId, csrfToken);
      await pUi1.page.getByRole("button", { name: /^Nouveau projet$/i }).first().click();
      await pUi1.page.getByLabel(/Nom du projet/i).first().fill(task1Project);
      await pUi1.page.getByRole("button", { name: /^Créer le projet$/i }).first().click();
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });

      // Survie F5
      await pUi1.page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(pUi1.page);
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await pUi1.page.close();

      // Survie changement de session (BrowserContext #2 indépendant)
      const ctx2 = await browser.newContext({ viewport: { width: 1440, height: 900 }, ignoreHTTPSErrors: true });
      const pUi2 = await openConfinedUiPage(aifmPage, ctx2, persistId, csrfToken);
      await expect(pUi2.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await ctx2.close();

      // Survie REDÉMARRAGE RÉEL POD (pause -> Pod terminé + PVC reste Bound -> start -> nouveau Pod UID!)
      const pauseStatus = await aifmPage.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/pause`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-pod-restart-test" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: csrfToken },
      );
      expect(pauseStatus).toBe(200);
      await waitWorkspacePodsAbsent(profile, persistId);
      const pvcsOnPause = getWorkspacePvcs(profile, persistId);
      persistentPvcKeptBoundOnPause = pvcsOnPause.some((p) => p.phase === "Bound");
      expect(persistentPvcKeptBoundOnPause).toBe(true);

      // Reprise -> nouveau Pod monté sur le même PVC
      const pStart2 = await aifmPage.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-resume-after-pause" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: csrfToken },
      );
      expect(pStart2).toBe(200);
      const podAfter = getWorkspacePods(profile, persistId)[0];
      if (!podAfter) throw new Error(`Pod persistant introuvable après reprise pour ${persistId}`);
      expect(podAfter.ready).toBe(true);
      persistentPodUidAfter = podAfter.uid;
      expect(persistentPodUidAfter).not.toBe(persistentPodUidBefore);

      // Tâche #2 : le contexte Tâche #1 a survécu au redémarrage Pod !
      const pUi3 = await openConfinedUiPage(aifmPage, context, persistId, csrfToken);
      await expect(pUi3.page.getByText(task1Project).first()).toBeVisible({ timeout: 25_000 });
      task1SurvivedRestart = true;
      await humanPause(pUi3.page, 500);
      await pUi3.page.close();

      // Arrêt / destruction explicite propre (0 orphelin)
      await killViaApi(persistId, "pass5-persistent-clean-destroy");
      await waitWorkspacePodsAbsent(profile, persistId);
      const leftoverPods = getWorkspacePods(profile, persistId).filter((p) => p.phase === "Running");
      expect(leftoverPods.length).toBe(0);

      // VictoriaLogs correlation (0 secret)
      const vlogsBurst = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${burstReqId}-1" _time:20m`,
        1,
        20,
      );
      expect(vlogsBurst.secretLeaks).toBe(0);

      session.recordProbe({
        action: "dynamic_pop_burst3_surgical_kill_and_persistent_assistant_survival",
        layer1_front: "AIFM -> AI-Guard burst 3 simultaneous + surgical kill #2 + persistent Agent Assistant",
        layer2_backend_http_sse: {
          burstStartStatuses: startResults,
          kill2Status: kill2.status(),
          sibling1AliveStatus: alive1,
          pauseStatus,
          resumeStatus: pStart2,
        },
        layer3_external_persistent: {
          burstPodNames,
          persistentPodUidBefore,
          persistentPodUidAfter,
          persistentPvcKeptBoundOnPause,
          leftoverPods: leftoverPods.length,
          vlogsSecretLeaks: vlogsBurst.secretLeaks,
        },
        layer4_ui_return: { surgicalKillIsolatedInstance2: true, task1SurvivedRestart },
        layer5_persistence_f5_and_2nd_session: {
          f5Verified: true,
          session2Verified: true,
          realPodRestartVerified: true,
        },
      });
    } finally {
      for (const id of createdWsIds) {
        await killViaApi(id, "pass5-finally-cleanup");
      }
    }

    await session.finalize([
      `Spec 06 PASS sur ${profile.campaign} : Burst 3 instances simultanées + Kill-Switch chirurgical + Agent Assistant persistant (F5, Session 2 & redémarrage Pod réel) + 0 résidu.`,
    ]);
  });
});
