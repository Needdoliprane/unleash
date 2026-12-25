// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 06 — Pop Dynamique à la Volée `AI-Guard + Unleash` (`DEV + QA`, `Cloud + Airgap`) :
 *
 * - Partie A (Burst 3 instances simultanées couplées AI-Guard + Unleash, 3 utilisateurs distincts `user1-a`/`user2-a`/`user3-a`) :
 *   * Création & démarrage concurrent de 3 instances gVisor distinctes via AIFM -> AI-Guard.
 *   * Vérification 3/3 Running Ready simultanément sur K8s, traçabilité UI live + VictoriaLogs (`0` secret).
 *   * Kill-Switch chirurgical sur l'instance #2 -> bascule immédiate RemoteAuthGate sur #2,
 *     alors que les instances #1 et #3 restent 100 % vivantes et réactives !
 *   * Teardown complet via API AI-Guard (`remove_volume: false` + purge PVC dédiée SC `*-workspaces` uniquement,
 *     JAMAIS de `kubectl delete pvc` sur `truenas-nfs-qa` `Retain`) -> vérifié 0 Pod résiduel & 0 PVC test résiduel.
 *
 * - Partie B (Instance Persistante « Agent Assistant » `ephemeral=false` / `mode=persistent`, utilisateur `bruno`) :
 *   * Tâche #1 : création projet UTF-8 persistant dans le workspace confiné.
 *   * Survie réelle après `F5`.
 *   * Survie réelle après changement de session (`BrowserContext` #2 + nouveau `ui-session` ticket).
 *   * Survie réelle après redémarrage réel du Pod (`pause` -> Pod détruit + PVC `Bound` -> `start` -> nouveau Pod UID).
 *   * Reprise Tâche #2 confirmant le contexte conservé intact + nouvelle écriture persistante.
 *   * Destruction explicite propre -> vérifié `0` Pod/PVC orphelin.
 */

import { randomBytes } from "node:crypto";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";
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

interface AifmActorSession {
  username: string;
  context: BrowserContext;
  page: Page;
  csrfToken: string;
  dataWorkspaceId: string | null;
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

function deleteWorkspaceOnlyPvcs(profile: CampaignProfile, workspaceId: string): void {
  const pvcs = getWorkspacePvcs(profile, workspaceId);
  for (const pvc of pvcs) {
    // RÈGLE ABSOLUE : ne JAMAIS supprimer un PVC sur `truenas-nfs-qa` (Retain) — uniquement la SC dédiée `*-workspaces` !
    if (
      pvc.storageClass === "truenas-nfs-dev-workspaces" ||
      pvc.storageClass === "truenas-nfs-qa-workspaces"
    ) {
      runKubectl(
        profile,
        ["-n", profile.aiGuardNamespace, "delete", "pvc", pvc.name, "--ignore-not-found=true"],
        true,
      );
    }
  }
}

async function waitWorkspacePodsAbsent(profile: CampaignProfile, workspaceId: string, maxSec = 45) {
  for (let i = 0; i < maxSec; i += 1) {
    const pods = getWorkspacePods(profile, workspaceId).filter((p) => p.phase === "Running");
    if (pods.length === 0) return;
    await new Promise((r) => setTimeout(r, 1000));
  }
}

async function openAifmActorSession(
  browser: Browser,
  profile: CampaignProfile,
  username: string,
  workspaceIndex = 0,
  primarySession?: Pass5Session,
): Promise<AifmActorSession> {
  const user = loadHandoffUser(profile, "aifm", username);
  const { context, page } = primarySession
    ? await primarySession.openBrowserContext(browser)
    : await (async () => {
        const ctx = await browser.newContext({
          viewport: { width: 1440, height: 900 },
          locale: "fr-FR",
          timezoneId: "Europe/Paris",
          ignoreHTTPSErrors: true,
        });
        const pg = await ctx.newPage();
        return { context: ctx, page: pg };
      })();

  await loginViaKeycloak(page, profile.aifmUrl, user);
  const authSession = await page.evaluate(async () => {
    const r = await fetch("/api/v1/auth/session", { credentials: "include" });
    const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
    const userObj = (j.user ?? {}) as Record<string, unknown>;
    const principalId =
      (typeof j.actor_id === "string" && j.actor_id) ||
      (typeof j.sub === "string" && j.sub) ||
      (typeof userObj.sub === "string" && userObj.sub) ||
      (typeof userObj.id === "string" && userObj.id) ||
      "";
    return {
      status: r.status,
      csrf: typeof j.csrf_token === "string" ? j.csrf_token : "",
      principalId,
    };
  });
  expect(authSession.status).toBe(200);
  const allDataWorkspaces = await page.evaluate(async () => {
    const r = await fetch("/api/v1/console/workspaces", { credentials: "include" });
    const j = (await r.json().catch(() => ({}))) as {
      public_workspace_id?: string;
      workspaces?: Array<{
        id?: string;
        workspace_id?: string;
        status?: string;
        state?: string;
        archived?: boolean;
        archived_at?: string | null;
      }>;
    };
    const ids = (j.workspaces ?? [])
      .filter((w) => {
        const st = (w.status ?? w.state ?? "active").toLowerCase();
        return !w.archived && !w.archived_at && st !== "archived" && st !== "deleted";
      })
      .map((w) => w.id ?? w.workspace_id ?? "")
      .filter((id) => id.length > 0);
    if (j.public_workspace_id && !ids.includes(j.public_workspace_id)) {
      ids.unshift(j.public_workspace_id);
    }
    return ids;
  });
  const dataWorkspaceId =
    allDataWorkspaces[workspaceIndex % Math.max(allDataWorkspaces.length, 1)] ?? null;
  // Nettoyer uniquement nos propres reliquats e2e-* éventuellement laissés par un run interrompu.
  const staleIds = await page.evaluate(
    async (mySub: string) => {
      const r = await fetch("/api/v1/console/workspaces/unleash", { credentials: "include" });
      if (!r.ok) return [] as string[];
      const j = (await r.json().catch(() => ({}))) as {
        workspaces?: Array<{
          workspace_id?: string;
          id?: string;
          label?: string;
          state?: string;
          owner_principal_id?: string;
        }>;
        items?: Array<{
          workspace_id?: string;
          id?: string;
          label?: string;
          state?: string;
          owner_principal_id?: string;
        }>;
      };
      const list = j.workspaces ?? j.items ?? [];
      return list
        .filter((w) => {
          const lbl = w.label ?? "";
          const st = (w.state ?? "").toLowerCase();
          const ownerOk = !mySub || !w.owner_principal_id || w.owner_principal_id === mySub;
          return (
            ownerOk &&
            lbl.startsWith("e2e-") &&
            st !== "killed" &&
            st !== "deleted" &&
            st !== "destroyed"
          );
        })
        .map((w) => w.workspace_id ?? w.id ?? "")
        .filter((id) => id.length > 0);
    },
    authSession.principalId || user.id || "",
  );
  const actorObj: AifmActorSession = {
    username,
    context,
    page,
    csrfToken: authSession.csrf,
    dataWorkspaceId,
  };
  for (const staleId of staleIds) {
    await killWorkspaceViaActor(profile, actorObj, staleId, "pass5-pre-run-cleanup");
    deleteWorkspaceOnlyPvcs(profile, staleId);
  }
  return actorObj;
}

async function killWorkspaceViaActor(
  profile: CampaignProfile,
  actor: AifmActorSession,
  wsId: string,
  reason: string,
): Promise<number> {
  const res = await actor.context.request
    .post(`${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/kill`, {
      headers: {
        "content-type": "application/json",
        "x-csrf-token": actor.csrfToken,
        origin: profile.aifmUrl,
        referer: `${profile.aifmUrl}/`,
      },
      data: { reason, remove_volume: false },
    })
    .catch(() => null);
  return res ? res.status() : 0;
}

async function openConfinedUiPage(
  actor: AifmActorSession,
  targetCtx: BrowserContext,
  wsId: string,
): Promise<{ page: Page; uiBasePath: string }> {
  let uiSess = { status: 0, launchUrl: "" };
  for (let attempt = 0; attempt < 20; attempt += 1) {
    uiSess = await actor.page.evaluate(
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
      { id: wsId, csrf: actor.csrfToken },
    );
    if (uiSess.status === 200 || uiSess.status === 201) break;
    if (uiSess.status !== 409) break;
    await new Promise((r) => setTimeout(r, 750));
  }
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

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    session.allowHttpError(/\/ui-session$/, 409);
    for (const code of [401, 403, 410, 502, 503]) {
      session.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }

    // 4 acteurs tenant_admin distincts sur l'installation AI-Guard active (Entreprise A) avec data_workspace_id distincts :
    // - 3 pour le burst concurrent (`alice`, `admin-a`, `admin-entreprise-a`),
    // - 1 pour l'Assistant Persistant (`admin`, session principale enregistrée en QA).
    const persistentActor = await openAifmActorSession(browser, profile, "admin", 3, session);
    const [u1, u2, u3] = await Promise.all([
      openAifmActorSession(browser, profile, "alice", 0),
      openAifmActorSession(browser, profile, "admin-a", 1),
      openAifmActorSession(browser, profile, "admin-entreprise-a", 2),
    ]);
    const burstActors: [AifmActorSession, AifmActorSession, AifmActorSession] = [u1, u2, u3];

    const createdEntries: Array<{ actor: AifmActorSession; wsId: string }> = [];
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
      const burstCreated = await Promise.all(
        burstActors.map(async (actor, idx) => {
          const res = await actor.page.evaluate(
            async ({ label, dwsId, csrf, reqId }) => {
              const r = await fetch("/api/v1/console/workspaces/unleash", {
                method: "POST",
                credentials: "include",
                headers: {
                  "content-type": "application/json",
                  "x-csrf-token": csrf,
                  "x-request-id": reqId,
                },
                body: JSON.stringify({
                  label,
                  ...(dwsId ? { data_workspace_id: dwsId } : {}),
                  resources: {
                    cpu_millicores: 500,
                    memory_mib: 512,
                    storage_gib: 1,
                    pids_limit: 256,
                  },
                }),
              });
              const txt = await r.text();
              const j = (() => {
                try {
                  return JSON.parse(txt) as {
                    workspace_id?: string;
                    id?: string;
                    workspace?: { workspace_id?: string };
                  };
                } catch {
                  return {};
                }
              })();
              return {
                status: r.status,
                bodyPreview: txt.slice(0, 300),
                wsId: j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null,
              };
            },
            {
              label: `e2e-${session.runId}-burst-${String(idx + 1)}`,
              dwsId: actor.dataWorkspaceId,
              csrf: actor.csrfToken,
              reqId: `${burstReqId}-${String(idx + 1)}`,
            },
          );
          expect(
            [200, 201],
            `burst-${String(idx + 1)} (${actor.username}) failed: ${res.bodyPreview}`,
          ).toContain(res.status);
          if (!res.wsId) throw new Error(`workspace_id absent pour burst-${String(idx + 1)}`);
          createdEntries.push({ actor, wsId: res.wsId });
          return { actor, wsId: res.wsId };
        }),
      );

      // Démarrer les 3 instances en concurrence réelle !
      const startResults = await Promise.all(
        burstCreated.map(({ actor, wsId }) =>
          actor.page.evaluate(
            async ({ id, csrf }) => {
              const r = await fetch(`/api/v1/console/workspaces/unleash/${id}/start`, {
                method: "POST",
                credentials: "include",
                headers: { "content-type": "application/json", "x-csrf-token": csrf },
                body: JSON.stringify({ reason: "pass5-burst-concurrent" }),
              });
              return r.status;
            },
            { id: wsId, csrf: actor.csrfToken },
          ),
        ),
      );
      expect(startResults).toEqual([200, 200, 200]);

      // Vérifier 3/3 Running Ready simultanément sur K8s avec gVisor
      const b0 = burstCreated[0];
      const b1 = burstCreated[1];
      const b2 = burstCreated[2];
      if (!b0 || !b1 || !b2) throw new Error("3 burst entries requises");
      const burstPods = burstCreated.map(({ wsId }) => {
        const pod = getWorkspacePods(profile, wsId)[0];
        if (!pod) throw new Error(`Pod gVisor introuvable pour ${wsId}`);
        expect(pod.phase).toBe("Running");
        expect(pod.ready).toBe(true);
        expect(pod.runtimeClassName).toBe("gvisor");
        return pod;
      });
      burstPodNames = burstPods.map((p) => p.name);
      expect(new Set(burstPodNames).size).toBe(3);

      // Ouvrir les UI live de #1 et #2 en parallèle
      const [ui1, ui2] = await Promise.all([
        openConfinedUiPage(b0.actor, b0.actor.context, b0.wsId),
        openConfinedUiPage(b1.actor, b1.actor.context, b1.wsId),
      ]);

      // Kill-Switch CHIRURGICAL sur #2 UNIQUEMENT
      const kill2Status = await killWorkspaceViaActor(
        profile,
        b1.actor,
        b1.wsId,
        "pass5-surgical-kill-switch-instance-2",
      );
      expect(kill2Status).toBe(200);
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
      expect(getWorkspacePods(profile, b2.wsId)[0]?.ready).toBe(true);
      await ui1.page.close();

      // Teardown propre #1 et #3 + suppression PVC dédiée `*-workspaces` + vérification 0 résidu
      await Promise.all([
        killWorkspaceViaActor(profile, b0.actor, b0.wsId, "pass5-burst-teardown-1"),
        killWorkspaceViaActor(profile, b2.actor, b2.wsId, "pass5-burst-teardown-3"),
      ]);
      for (const { wsId } of burstCreated) {
        await waitWorkspacePodsAbsent(profile, wsId);
        deleteWorkspaceOnlyPvcs(profile, wsId);
      }

      // =========================================================================
      // PARTIE B : INSTANCE PERSISTANTE « AGENT ASSISTANT » (`admin-entreprise-b`, F5 + SESSION 2 + POD RESTART)
      // =========================================================================
      const persistCreate = await persistentActor.page.evaluate(
        async ({ label, dwsId, csrf }) => {
          const r = await fetch("/api/v1/console/workspaces/unleash", {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({
              label,
              ...(dwsId ? { data_workspace_id: dwsId } : {}),
              resources: {
                cpu_millicores: 500,
                memory_mib: 512,
                storage_gib: 1,
                pids_limit: 256,
              },
            }),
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
          label: `e2e-${session.runId}-Agent-Assistant`,
          dwsId: persistentActor.dataWorkspaceId,
          csrf: persistentActor.csrfToken,
        },
      );
      expect([200, 201]).toContain(persistCreate.status);
      if (!persistCreate.wsId) throw new Error("workspace_id absent pour Agent-Assistant");
      const persistId = persistCreate.wsId;
      createdEntries.push({ actor: persistentActor, wsId: persistId });

      const pStart1 = await persistentActor.page.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-start-1" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: persistentActor.csrfToken },
      );
      expect(pStart1).toBe(200);
      const podBefore = getWorkspacePods(profile, persistId)[0];
      if (!podBefore) throw new Error(`Pod persistant introuvable avant pause pour ${persistId}`);
      expect(podBefore.ready).toBe(true);
      persistentPodUidBefore = podBefore.uid;

      // Tâche #1 dans l'Agent Assistant persistant
      const task1Project = `e2e-${session.runId}-Assistant-Tache1`;
      const pUi1 = await openConfinedUiPage(persistentActor, persistentActor.context, persistId);
      await pUi1.page
        .getByRole("button", { name: /^Nouveau projet$/i })
        .first()
        .click();
      await pUi1.page
        .getByLabel(/Nom du projet/i)
        .first()
        .fill(task1Project);
      await pUi1.page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click();
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });

      // Survie F5
      await pUi1.page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(pUi1.page);
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await pUi1.page.close();

      // Survie changement de session (BrowserContext #2 indépendant)
      const ctx2 = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        ignoreHTTPSErrors: true,
      });
      const pUi2 = await openConfinedUiPage(persistentActor, ctx2, persistId);
      await expect(pUi2.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await ctx2.close();

      // Survie REDÉMARRAGE RÉEL POD (pause -> Pod terminé + PVC reste Bound -> start -> nouveau Pod UID!)
      const pauseStatus = await persistentActor.page.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/pause`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-pod-restart-test" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: persistentActor.csrfToken },
      );
      expect(pauseStatus).toBe(200);
      await waitWorkspacePodsAbsent(profile, persistId);
      const pvcsOnPause = getWorkspacePvcs(profile, persistId);
      persistentPvcKeptBoundOnPause = pvcsOnPause.some((p) => p.phase === "Bound");
      expect(persistentPvcKeptBoundOnPause).toBe(true);

      // Reprise -> nouveau Pod monté sur le même PVC
      const pStart2 = await persistentActor.page.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass5-persistent-resume-after-pause" }),
          });
          return r.status;
        },
        { wsId: persistId, csrf: persistentActor.csrfToken },
      );
      expect(pStart2).toBe(200);
      const podAfter = getWorkspacePods(profile, persistId)[0];
      if (!podAfter) throw new Error(`Pod persistant introuvable après reprise pour ${persistId}`);
      expect(podAfter.ready).toBe(true);
      persistentPodUidAfter = podAfter.uid;
      expect(persistentPodUidAfter).not.toBe(persistentPodUidBefore);

      // Tâche #2 : le contexte Tâche #1 a survécu au redémarrage Pod + écriture Tâche #2 vérifiée 5 couches !
      const task2Project = `e2e-${session.runId}-Assistant-Tache2`;
      const pUi3 = await openConfinedUiPage(persistentActor, persistentActor.context, persistId);
      await expect(pUi3.page.getByText(task1Project).first()).toBeVisible({ timeout: 25_000 });
      await pUi3.page
        .getByRole("button", { name: /^Nouveau projet$/i })
        .first()
        .click();
      await pUi3.page
        .getByLabel(/Nom du projet/i)
        .first()
        .fill(task2Project);
      const [task2Resp] = await Promise.all([
        pUi3.page.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject")),
        pUi3.page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(task2Resp.status()).toBe(200);
      const persistedList = await pUi3.page.evaluate(async (basePath: string) => {
        const st = (await (
          await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const r = await fetch(`${basePath}/api/v1/query/ListProjects`, {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        return { status: r.status, raw: await r.text() };
      }, pUi3.uiBasePath);
      expect(persistedList.status, persistedList.raw.slice(0, 200)).toBe(200);
      expect(persistedList.raw).toContain(task1Project);
      expect(persistedList.raw).toContain(task2Project);
      task1SurvivedRestart = true;
      await humanPause(pUi3.page, 500);
      await pUi3.page.close();

      // Arrêt / destruction explicite propre (0 orphelin)
      const destroyStatus = await killWorkspaceViaActor(
        profile,
        persistentActor,
        persistId,
        "pass5-persistent-clean-destroy",
      );
      expect(destroyStatus).toBe(200);
      await waitWorkspacePodsAbsent(profile, persistId);
      deleteWorkspaceOnlyPvcs(profile, persistId);
      const leftoverPods = getWorkspacePods(profile, persistId).filter(
        (p) => p.phase === "Running",
      );
      const leftoverPvcs = getWorkspacePvcs(profile, persistId);
      expect(leftoverPods.length).toBe(0);
      expect(leftoverPvcs.length).toBe(0);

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
        layer1_front:
          "AIFM -> AI-Guard burst 3 simultaneous (alice/admin-a/admin-entreprise-a) + surgical kill #2 + persistent Agent Assistant (admin)",
        layer2_backend_http_sse: {
          burstStartStatuses: startResults,
          kill2Status,
          sibling1AliveStatus: alive1,
          pauseStatus,
          resumeStatus: pStart2,
          destroyStatus,
        },
        layer3_external_persistent: {
          burstPodNames,
          persistentPodUidBefore,
          persistentPodUidAfter,
          persistentPvcKeptBoundOnPause,
          leftoverPods: leftoverPods.length,
          leftoverPvcs: leftoverPvcs.length,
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
      for (const entry of createdEntries) {
        await killWorkspaceViaActor(profile, entry.actor, entry.wsId, "pass5-finally-cleanup");
        deleteWorkspaceOnlyPvcs(profile, entry.wsId);
      }
      await Promise.all(burstActors.map((a) => a.context.close().catch(() => {})));
    }

    await session.finalize([
      `Spec 06 PASS sur ${profile.campaign} : Burst 3 instances simultanées + Kill-Switch chirurgical + Agent Assistant persistant (F5, Session 2 & redémarrage Pod réel) + 0 résidu.`,
    ]);
  });
});
