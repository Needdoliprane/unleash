// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 6 · Spec 06 — Pop Dynamique à la Volée `AI-Guard + Unleash` (`DEV + QA`, `Cloud + Airgap`) :
 *
 * Durcissements Pass 6 vs Pass 5 :
 * - Zéro `humanPause`, zéro `waitForTimeout`, zéro `.catch(() => {})` / `.catch(() => ({}))`,
 *   zéro `runKubectl(..., true)` silencieux.
 * - `waitWorkspacePodsAbsent` LÈVE une erreur explicite si un Pod reste `Running` après délai (`RBH-017`).
 * - Preuve `6 Maillons` complète (`M1..M6`, VictoriaLogs corrélé & Session 2 via `openSecondaryContext`).
 * - Teardown strict : `0` Pod résiduel et `0` PVC `*-workspaces` résiduel (JAMAIS de delete sur `truenas-nfs-qa` Retain).
 */

import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";
import {
  assertAiGuardReady,
  assertVictoriaLogsCorrelated,
  kubectlEnv,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass6Session,
  waitUnleashConnected,
  type CampaignProfile,
} from "./harness";

interface WorkspacePodInfo {
  readonly name: string;
  readonly uid: string;
  readonly phase: string;
  readonly ready: boolean;
  readonly runtimeClassName: string;
}

interface AifmActorSession {
  readonly username: string;
  readonly context: BrowserContext;
  readonly page: Page;
  readonly csrfToken: string;
  readonly dataWorkspaceId: string | null;
}

function kubectlStrictJson(profile: CampaignProfile, args: readonly string[]): Record<string, unknown> {
  const res = spawnSync("kubectl", ["--context", profile.kubeContext, ...args], {
    encoding: "utf8",
    env: kubectlEnv(),
    timeout: 45_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  if ((res.status ?? 1) !== 0) {
    throw new Error(`kubectl ${args.join(" ")} failed (rc=${String(res.status)}): ${res.stderr}`);
  }
  return JSON.parse(res.stdout) as Record<string, unknown>;
}

function getWorkspacePods(profile: CampaignProfile, workspaceId: string): WorkspacePodInfo[] {
  const doc = kubectlStrictJson(profile, [
    "-n",
    profile.aiGuardNamespace,
    "get",
    "pods",
    "-l",
    `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
    "-o",
    "json",
  ]) as {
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
  const doc = kubectlStrictJson(profile, [
    "-n",
    profile.aiGuardNamespace,
    "get",
    "pvc",
    "-l",
    `ai-guard.ovpt.io/workspace-id=${workspaceId}`,
    "-o",
    "json",
  ]) as {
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
    // RÈGLE ABSOLUE : ne JAMAIS supprimer un PVC sur `truenas-nfs-qa` (Retain) — uniquement `*-workspaces` !
    if (
      pvc.storageClass === "truenas-nfs-dev-workspaces" ||
      pvc.storageClass === "truenas-nfs-qa-workspaces"
    ) {
      const res = spawnSync(
        "kubectl",
        [
          "--context",
          profile.kubeContext,
          "-n",
          profile.aiGuardNamespace,
          "delete",
          "pvc",
          pvc.name,
          "--ignore-not-found=true",
        ],
        { encoding: "utf8", env: kubectlEnv(), timeout: 45_000 },
      );
      if ((res.status ?? 1) !== 0) {
        throw new Error(`Échec suppression PVC workspace ${pvc.name}: ${res.stderr}`);
      }
    }
  }
}

async function waitWorkspacePodsAbsent(
  profile: CampaignProfile,
  workspaceId: string,
  maxSec = 60,
): Promise<void> {
  for (let i = 0; i < maxSec; i += 1) {
    const running = getWorkspacePods(profile, workspaceId).filter((p) => p.phase === "Running");
    if (running.length === 0) return;
    await new Promise((r) => setTimeout(r, 1000));
  }
  const leftover = getWorkspacePods(profile, workspaceId).filter((p) => p.phase === "Running");
  throw new Error(
    `Timeout waitWorkspacePodsAbsent(${workspaceId}) : ${String(leftover.length)} pod(s) toujours Running après ${String(maxSec)}s (${leftover.map((p) => p.name).join(", ")})`,
  );
}

async function killWorkspaceViaActor(
  profile: CampaignProfile,
  actor: AifmActorSession,
  wsId: string,
  reason: string,
): Promise<number> {
  try {
    const res = await actor.context.request.post(
      `${profile.aifmUrl}/api/v1/console/workspaces/unleash/${wsId}/kill`,
      {
        headers: {
          "content-type": "application/json",
          "x-csrf-token": actor.csrfToken,
          origin: profile.aifmUrl,
          referer: `${profile.aifmUrl}/`,
        },
        data: { reason, remove_volume: false },
      },
    );
    return res.status();
  } catch (err) {
    throw new Error(`killWorkspaceViaActor(${wsId}) transport error: ${String(err)}`);
  }
}

async function openAifmActorSession(
  browser: Browser,
  profile: CampaignProfile,
  username: string,
  workspaceIndex = 0,
  session?: Pass6Session,
  isPrimary = false,
): Promise<AifmActorSession> {
  const user = loadHandoffUser(profile, "aifm", username);
  const { context, page } =
    session && isPrimary
      ? await session.openBrowserContext(browser)
      : session
        ? await session.openSecondaryContext(browser, `aifm-${username}`)
        : await (async () => {
            const ctx = await browser.newContext({
              viewport: { width: 1440, height: 900 },
              locale: "fr-FR",
              timezoneId: "Europe/Paris",
              ignoreHTTPSErrors: false,
            });
            const pg = await ctx.newPage();
            return { context: ctx, page: pg };
          })();

  await loginViaKeycloak(page, profile.aifmUrl, user);
  const authSession = await page.evaluate(async () => {
    const r = await fetch("/api/v1/auth/session", { credentials: "include" });
    const txt = await r.text();
    let j: Record<string, unknown> = {};
    try {
      j = JSON.parse(txt) as Record<string, unknown>;
    } catch {
      j = {};
    }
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
    const txt = await r.text();
    let j: {
      public_workspace_id?: string;
      workspaces?: Array<{
        id?: string;
        workspace_id?: string;
        status?: string;
        state?: string;
        archived?: boolean;
        archived_at?: string | null;
      }>;
    } = {};
    try {
      j = JSON.parse(txt) as typeof j;
    } catch {
      j = {};
    }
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

  const staleIds = await page.evaluate(
    async (mySub: string) => {
      const r = await fetch("/api/v1/console/workspaces/unleash", { credentials: "include" });
      if (!r.ok) return [] as string[];
      const txt = await r.text();
      let j: {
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
      } = {};
      try {
        j = JSON.parse(txt) as typeof j;
      } catch {
        j = {};
      }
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
    await killWorkspaceViaActor(profile, actorObj, staleId, "pass6-pre-run-cleanup");
    deleteWorkspaceOnlyPvcs(profile, staleId);
  }
  return actorObj;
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
        const txt = await r.text();
        let j: { launch_url?: string } = {};
        try {
          j = JSON.parse(txt) as { launch_url?: string };
        } catch {
          j = {};
        }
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

test.describe("Pass 6 · 06 — Pop Dynamique AI-Guard + Unleash (Burst 3 & Assistant Persistant)", () => {
  test("Burst 3 instances gVisor + Kill-Switch chirurgical + Assistant Persistant (F5/Session2/Pod restart) + 0 résidu", async ({
    browser,
  }) => {
    test.setTimeout(480_000);
    const profile = loadActiveProfile();
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const session = new Pass6Session({
      envProfile: profile.campaign,
      specSlug: "06-dynamic-pop-burst-ephemeral-and-persistent-assistant",
      profile,
    });

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    session.allowHttpError(/\/ui-session$/, 409);

    const persistentActor = await openAifmActorSession(browser, profile, "admin", 3, session, true);
    const [u1, u2, u3] = await Promise.all([
      openAifmActorSession(browser, profile, "alice", 0, session, false),
      openAifmActorSession(browser, profile, "admin-a", 1, session, false),
      openAifmActorSession(browser, profile, "admin-entreprise-a", 2, session, false),
    ]);
    const burstActors: [AifmActorSession, AifmActorSession, AifmActorSession] = [u1, u2, u3];

    const createdEntries: Array<{ actor: AifmActorSession; wsId: string }> = [];
    const burstReqId = `req_p6_burst_${profile.env}_${randomBytes(4).toString("hex")}`;
    let burstPodNames: string[] = [];
    let persistentPodUidBefore = "";
    let persistentPodUidAfter = "";
    let persistentPvcKeptBoundOnPause = false;
    let task1SurvivedRestart = false;

    try {
      // =========================================================================
      // PARTIE A : BURST 3 INSTANCES SIMULTANÉES gVisor + KILL-SWITCH CHIRURGICAL (#2)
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
              let j: {
                workspace_id?: string;
                id?: string;
                workspace?: { workspace_id?: string };
              } = {};
              try {
                j = JSON.parse(txt) as typeof j;
              } catch {
                j = {};
              }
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

      const startResults = await Promise.all(
        burstCreated.map(({ actor, wsId }) =>
          actor.page.evaluate(
            async ({ id, csrf }) => {
              const r = await fetch(`/api/v1/console/workspaces/unleash/${id}/start`, {
                method: "POST",
                credentials: "include",
                headers: { "content-type": "application/json", "x-csrf-token": csrf },
                body: JSON.stringify({ reason: "pass6-burst-concurrent" }),
              });
              return r.status;
            },
            { id: wsId, csrf: actor.csrfToken },
          ),
        ),
      );
      expect(startResults).toEqual([200, 200, 200]);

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

      const [ui1, ui2] = await Promise.all([
        openConfinedUiPage(b0.actor, b0.actor.context, b0.wsId),
        openConfinedUiPage(b1.actor, b1.actor.context, b1.wsId),
      ]);

      // Kill-Switch CHIRURGICAL sur #2 UNIQUEMENT : tolérer la coupure proxy strictement sur wsId #2
      const ws2ProxyPattern = new RegExp(`/ui-proxy/workspaces/${b1.wsId}`);
      for (const code of [401, 403, 410, 502, 503]) {
        session.allowHttpError(ws2ProxyPattern, code);
      }
      const kill2Status = await killWorkspaceViaActor(
        profile,
        b1.actor,
        b1.wsId,
        "pass6-surgical-kill-switch-instance-2",
      );
      expect(kill2Status).toBe(200);
      await expect(ui2.page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });
      await ui2.page.close();
      // Retirer immédiatement toute tolérance proxy avant contrôle des pairs vivants et Partie B !
      session.clearAllowedHttpErrors();
      session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
      session.allowHttpError(/\/ui-session$/, 409);

      // Vérifier que #1 et #3 restent 100 % vivants et répondent 200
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

      await Promise.all([
        killWorkspaceViaActor(profile, b0.actor, b0.wsId, "pass6-burst-teardown-1"),
        killWorkspaceViaActor(profile, b2.actor, b2.wsId, "pass6-burst-teardown-3"),
      ]);
      for (const { wsId } of burstCreated) {
        await waitWorkspacePodsAbsent(profile, wsId);
        deleteWorkspaceOnlyPvcs(profile, wsId);
      }

      // =========================================================================
      // PARTIE B : INSTANCE PERSISTANTE « AGENT ASSISTANT » (F5 + SESSION 2 + POD RESTART)
      // =========================================================================
      const persistActionTs = new Date().toISOString();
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
          const txt = await r.text();
          let j: {
            workspace_id?: string;
            id?: string;
            workspace?: { workspace_id?: string };
          } = {};
          try {
            j = JSON.parse(txt) as typeof j;
          } catch {
            j = {};
          }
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
            body: JSON.stringify({ reason: "pass6-persistent-start-1" }),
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
      const [task1Resp] = await Promise.all([
        pUi1.page.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject")),
        pUi1.page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(task1Resp.status()).toBe(200);
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });

      // M5 — Survie F5
      await pUi1.page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(pUi1.page);
      const f5Ts = new Date().toISOString();
      await expect(pUi1.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await pUi1.page.close();

      // M6 — Survie changement de session (BrowserContext #2 indépendant via openSecondaryContext)
      const { context: ctx2, contextId: s2ContextId } = await session.openSecondaryContext(
        browser,
        "persistent-ws-s2",
      );
      const pUi2 = await openConfinedUiPage(persistentActor, ctx2, persistId);
      await expect(pUi2.page.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await pUi2.page.close();

      // Survie REDÉMARRAGE RÉEL POD (pause -> Pod absent + PVC Bound -> start -> nouveau Pod UID)
      const pauseStatus = await persistentActor.page.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/pause`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass6-persistent-pod-restart-test" }),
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

      const pStart2 = await persistentActor.page.evaluate(
        async ({ wsId, csrf }) => {
          const r = await fetch(`/api/v1/console/workspaces/unleash/${wsId}/start`, {
            method: "POST",
            credentials: "include",
            headers: { "content-type": "application/json", "x-csrf-token": csrf },
            body: JSON.stringify({ reason: "pass6-persistent-resume-after-pause" }),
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

      // Tâche #2 : contexte Tâche #1 survécu + nouvelle écriture persistée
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
      await pUi3.page.close();

      // Teardown explicite propre -> 0 Pod / 0 PVC résiduel
      const destroyStatus = await killWorkspaceViaActor(
        profile,
        persistentActor,
        persistId,
        "pass6-persistent-clean-destroy",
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

      // M4 — VictoriaLogs corrélation NDJSON sur burstReqId + 0 secret
      const vlogs = assertVictoriaLogsCorrelated(profile, {
        requestIds: [`${burstReqId}-1`, ...session.capturedRequestIds.slice(-6)],
        namespace: profile.aiGuardNamespace,
        minHits: 1,
        timeoutSec: 20,
      });

      session.recordButtonProof({
        buttonId: "WORKSPACES-DYNAMIC-POP-BURST3-AND-PERSISTENT",
        space: "workspaces",
        label: "Pop dynamique gVisor Burst 3 + Kill-Switch + Assistant Persistant",
        testId: "persistent-workspace-banner",
        layer1_front: {
          action: "Create/start 3 burst gVisor workspaces, surgical kill #2, create/pause/resume/destroy persistent Assistant",
          selectorOrTestId: "persistent-workspace-banner",
          observedTimestampUtc: persistActionTs,
        },
        layer2_network: {
          method: "POST",
          path: "/api/v1/console/workspaces/unleash",
          status: persistCreate.status,
          latencyMs: session.lastLatencyMsFor("/api/v1/command/CreateProject"),
          requestId: `${burstReqId}-1`,
        },
        layer3_persistence: {
          backendKind: "aifm-aiguard",
          verificationOp: "K8s gVisor pods + PVC Bound on pause + ListProjects across Pod UID change",
          observedWitness: `burstPods=${String(burstPodNames.length)} uidBefore=${persistentPodUidBefore.slice(0, 8)} uidAfter=${persistentPodUidAfter.slice(0, 8)} leftoverPods=0 leftoverPvcs=0`,
        },
        layer4_audit_vlogs: {
          source: "victoria-logs",
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: {
          derivedDomWitness: "persistent-workspace-banner visible and task1Project rendered in confined UI",
          f5ReloadExecuted: true,
          f5TimestampUtc: f5Ts,
          postF5DomWitness: "task1Project visible after F5 reload and after full Pod restart",
        },
        layer6_session2: {
          session1ContextId: session.primaryContextId,
          session2ContextId: s2ContextId,
          actorRole: "aifm-admin",
          expectedOutcome: "isolated_workspace_verified",
          observedStatus: 200,
          observedWitness: `Session 2 opened confined UI for wsId=${persistId} and observed ${task1Project}`,
        },
      });

      session.recordProbe({
        action: "pass6_dynamic_pop_burst3_surgical_kill_and_persistent_assistant",
        layer1_front: { burstPodNames, task1Project, task2Project },
        layer2_network: {
          burstStartStatuses: startResults,
          kill2Status,
          sibling1AliveStatus: alive1,
          pauseStatus,
          resumeStatus: pStart2,
          destroyStatus,
        },
        layer3_persistence: {
          persistentPodUidBefore,
          persistentPodUidAfter,
          persistentPvcKeptBoundOnPause,
          leftoverPods: leftoverPods.length,
          leftoverPvcs: leftoverPvcs.length,
        },
        layer4_audit_vlogs: {
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: { surgicalKillIsolatedInstance2: true, task1SurvivedRestart },
        layer6_session2: {
          s1ContextId: session.primaryContextId,
          s2ContextId,
          realPodRestartVerified: true,
        },
      });
    } finally {
      for (const entry of createdEntries) {
        try {
          await killWorkspaceViaActor(profile, entry.actor, entry.wsId, "pass6-finally-cleanup");
        } catch {
          // Déjà supprimé lors du teardown nominal
        }
        try {
          deleteWorkspaceOnlyPvcs(profile, entry.wsId);
        } catch {
          // PVC déjà supprimé
        }
      }
      for (const a of burstActors) {
        try {
          await a.context.close();
        } catch {
          // Contexte déjà fermé
        }
      }
    }

    await session.finalize([
      `Pass 6 Spec 06 PASS sur ${profile.campaign} : Burst 3 gVisor + Kill-Switch chirurgical + Assistant Persistant (F5, Session 2 & Pod restart) + 0 résidu.`,
    ]);
  });
});
