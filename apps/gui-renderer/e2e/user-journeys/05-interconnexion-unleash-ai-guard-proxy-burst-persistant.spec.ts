// SPDX-License-Identifier: Apache-2.0
/**
 * Film 05 — Interconnexion Unleash ↔ AI-Guard (`GuardPort v1.1`, Proxy `ws-ai-guard*`,
 * Pop Dynamique Burst `3` Éphémères + Agent Assistant Persistant, `0` résidu, Standard v5.3).
 * Promu de `e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - Partie A : Burst simultané de 3 instances gVisor distinctes (`alice`, `admin-a`, `admin-entreprise-a`),
 *   3/3 Running Ready en concurrence réelle, UI #2 ouverte SUR LA PAGE ENREGISTRÉE,
 *   Kill-Switch chirurgical sur #2 -> `remote-auth-gate` immédiat à l'écran tandis que #1 & #3 restent 100 % vivants,
 *   teardown complet 0 Pod / 0 PVC `*-workspaces`.
 * - Partie B : Agent Assistant Persistant (`admin`) sur la page enregistrée :
 *   Tâche #1 -> F5 -> Gouvernance `GuardPort v1.1` / `SuspendSubject` + `ResumeSubject` -> Session 2 indépendante ->
 *   Redémarrage RÉEL du Pod (`pause` -> Pod terminé + PVC `Bound` -> `start` -> nouveau Pod UID) ->
 *   Tâche #2 confirmant la survie intégrale de Tâche #1 -> destruction explicite 0 Pod / 0 PVC résiduel.
 * - RÈGLE ABSOLUE PVC QA : JAMAIS de suppression PVC `truenas-nfs-qa` (`Retain`) — uniquement `*-workspaces`.
 */

import { randomBytes, randomUUID } from "node:crypto";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";
import {
  assertAiGuardReady,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  queryVictoriaLogsWithRetry,
  runKubectl,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
  type CampaignProfile,
} from "./studio";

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
    // RÈGLE ABSOLUE PVC QA : ne JAMAIS supprimer un PVC sur `truenas-nfs-qa` (Retain) — uniquement `*-workspaces` !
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
    await new Promise((r) => setTimeout(r, 1_000));
  }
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

async function aifmPostWorkspaceAction(
  profile: CampaignProfile,
  actor: AifmActorSession,
  path: string,
  data: Record<string, unknown>,
  extraHeaders: Record<string, string> = {},
): Promise<{ status: number; raw: string }> {
  const res = await actor.context.request.post(`${profile.aifmUrl}${path}`, {
    headers: {
      "content-type": "application/json",
      "x-csrf-token": actor.csrfToken,
      origin: profile.aifmUrl,
      referer: `${profile.aifmUrl}/`,
      ...extraHeaders,
    },
    data,
  });
  return { status: res.status(), raw: await res.text() };
}

async function openAifmActorSession(
  browser: Browser,
  profile: CampaignProfile,
  username: string,
  workspaceIndex = 0,
  primaryStudio?: UserJourneyStudio,
): Promise<AifmActorSession> {
  const user = loadHandoffUser(profile, "aifm", username);
  const { context, page } = primaryStudio
    ? await primaryStudio.openBrowserContext(browser)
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
      return (j.workspaces ?? j.items ?? [])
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
    await killWorkspaceViaActor(profile, actorObj, staleId, "uj05-pre-run-cleanup");
    deleteWorkspaceOnlyPvcs(profile, staleId);
  }
  return actorObj;
}

async function openConfinedUiOnPage(
  profile: CampaignProfile,
  ownerActor: AifmActorSession,
  targetCtx: BrowserContext,
  targetPage: Page,
  wsId: string,
): Promise<{ uiBasePath: string }> {
  let uiSess = { status: 0, launchUrl: "" };
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const res = await aifmPostWorkspaceAction(
      profile,
      ownerActor,
      `/api/v1/console/workspaces/unleash/${wsId}/ui-session`,
      { ttl_seconds: 300 },
    );
    const j = (() => {
      try {
        return JSON.parse(res.raw) as { launch_url?: string };
      } catch {
        return {};
      }
    })();
    uiSess = { status: res.status, launchUrl: j.launch_url ?? "" };
    if (uiSess.status === 200 || uiSess.status === 201) break;
    if (uiSess.status !== 409) break;
    await new Promise((r) => setTimeout(r, 750));
  }
  expect([200, 201], `ui-session failed for ${wsId}: HTTP ${String(uiSess.status)}`).toContain(
    uiSess.status,
  );
  const parsed = new URL(uiSess.launchUrl);
  const ticket = parsed.searchParams.get("ticket");
  await targetCtx.clearCookies({ domain: parsed.hostname });
  const exch = await targetCtx.request.post(`${parsed.origin}${parsed.pathname}`, {
    data: { ticket },
  });
  expect(exch.status()).toBe(200);
  const exchJson = (await exch.json()) as { ui_base_path?: string };
  const uiBasePath = exchJson.ui_base_path ?? `/ui-proxy/workspaces/${wsId}`;
  await targetPage.goto(`${parsed.origin}${uiBasePath}/`, { waitUntil: "domcontentloaded" });
  await waitUnleashConnected(targetPage);
  await expect(targetPage.getByTestId("persistent-workspace-banner")).toBeVisible({
    timeout: 25_000,
  });
  return { uiBasePath };
}

test.describe("User Journey 05 — Unleash ↔ AI-Guard (Burst 3 Éphémères & Assistant Persistant)", () => {
  test("Burst 3 gVisor simultanés + Kill-Switch #2 + Agent Persistant (F5, Session 2, Pod restart, GuardPort) + 0 résidu", async ({
    browser,
  }) => {
    test.setTimeout(540_000);
    const profile = loadActiveProfile();
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "05-interconnexion-unleash-ai-guard-proxy-burst-persistant",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts + e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts",
        title_fr:
          "05 — Interconnexion Unleash ↔ AI-Guard : Burst 3 Éphémères & Assistant Persistant",
        title_en:
          "05 — Unleash ↔ AI-Guard Integration: 3-Pod Ephemeral Burst & Persistent Assistant",
        persona_fr: "Julien Garnier — Architecte Plateforme, NovaGrid Cloud",
        persona_en: "Julien Garnier — Platform Architect, NovaGrid Cloud",
        promise_fr:
          "Orchestrer à la volée 3 pods gVisor simultanés via AI-Guard avec kill chirurgical #2, puis opérer un Agent Assistant Persistant qui survit à F5, Session 2 et redémarrage réel de pod.",
        promise_en:
          "Dynamically burst 3 concurrent gVisor pods via AI-Guard with surgical kill on #2, then run a Persistent Assistant that survives F5, Session 2, and a real pod restart with zero residue.",
        magic_moments_fr: [
          "Burst concurrent de 3 ateliers gVisor (alice, admin-a, admin-entreprise-a) 3/3 Running Ready simultanés",
          "Kill-Switch chirurgical sur #2 en direct : bascule remote-auth-gate pendant que #1 et #3 restent vivants",
          "Agent Assistant Persistant (admin) : Tâche #1 survit à F5, Session 2 et redémarrage réel de Pod (nouveau UID, PVC Bound)",
          "Gouvernance GuardPort v1.1 (SuspendSubject / ResumeSubject) et teardown final à 0 Pod et 0 PVC résiduel",
        ],
        magic_moments_en: [
          "Concurrent burst of 3 gVisor workshops (alice, admin-a, admin-entreprise-a) 3/3 Running Ready simultaneously",
          "Live surgical Kill-Switch on #2: instant remote-auth-gate while #1 and #3 remain 100% alive",
          "Persistent Assistant (admin): Task #1 survives F5, Session 2, and real Pod restart (new UID, Bound PVC)",
          "GuardPort v1.1 subject governance (SuspendSubject / ResumeSubject) and zero-residue Pod/PVC teardown",
        ],
        limits_tested_fr: [
          "Concurrence réelle 3 pods gVisor distincts sans collision ni fuite entre sessions",
          "Pause/Start réel prouvant changement d'UID Pod avec conservation du PVC Bound et des données SQLite",
          "Teardown strictement limité aux PVC *-workspaces (jamais truenas-nfs-qa) et 0 secret VictoriaLogs",
        ],
        limits_tested_en: [
          "True 3-pod concurrent gVisor burst with zero cross-session collision or leakage",
          "Real Pause/Start proving new Pod UID with Bound PVC preservation and intact SQLite data",
          "Teardown strictly scoped to *-workspaces PVCs (never truenas-nfs-qa) with zero VictoriaLogs secrets",
        ],
        connected_products: ["unleash", "ai-guard", "ovpt-aifm", "keycloak-sso"],
      },
    });

    studio.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    studio.allowHttpError(/\/ui-session$/, 409);
    for (const code of [401, 403, 410, 502, 503]) {
      studio.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }
    studio.allowConsolePattern(/Failed to fetch|NetworkError|EventSource|401|403|410|502|503/i);

    // 4 acteurs distincts : `admin` possède le contexte/page enregistré, + 3 acteurs burst concurrents
    const persistentActor = await openAifmActorSession(browser, profile, "admin", 3, studio);
    const recordedPage = persistentActor.page;

    await studio.narrate(
      recordedPage,
      "Console AIFM & Passerelle AI-Guard Prête",
      "AIFM Console & AI-Guard Gateway Ready",
      "Julien orchestre un burst de 3 ateliers gVisor simultanés puis un Agent Assistant persistant.",
      "Julien orchestrates a 3-pod concurrent gVisor burst followed by a persistent Assistant Agent.",
      2_600,
    );

    const [u1, u2, u3] = await Promise.all([
      openAifmActorSession(browser, profile, "alice", 0),
      openAifmActorSession(browser, profile, "admin-a", 1),
      openAifmActorSession(browser, profile, "admin-entreprise-a", 2),
    ]);
    const burstActors: [AifmActorSession, AifmActorSession, AifmActorSession] = [u1, u2, u3];

    const createdEntries: Array<{ actor: AifmActorSession; wsId: string }> = [];
    const burstReqId = `req_uj05_burst_${profile.env}_${randomBytes(4).toString("hex")}`;
    let burstPodNames: string[] = [];
    let persistentPodUidBefore = "";
    let persistentPodUidAfter = "";
    let persistentPvcKeptBoundOnPause = false;
    let task1SurvivedRestart = false;
    let guardSuspendStatus = 0;
    let guardResumeStatus = 0;

    try {
      // =========================================================================
      // PARTIE A : BURST 3 INSTANCES SIMULTANÉES + KILL-SWITCH CHIRURGICAL (#2)
      // =========================================================================
      const burstCreated = await Promise.all(
        burstActors.map(async (actor, idx) => {
          const res = await aifmPostWorkspaceAction(
            profile,
            actor,
            "/api/v1/console/workspaces/unleash",
            {
              label: `e2e-${studio.runId}-burst-${String(idx + 1)}`,
              ...(actor.dataWorkspaceId ? { data_workspace_id: actor.dataWorkspaceId } : {}),
              resources: {
                cpu_millicores: 500,
                memory_mib: 512,
                storage_gib: 1,
                pids_limit: 256,
              },
            },
            { "x-request-id": `${burstReqId}-${String(idx + 1)}` },
          );
          expect(
            [200, 201],
            `burst-${String(idx + 1)} (${actor.username}) failed: ${res.raw.slice(0, 300)}`,
          ).toContain(res.status);
          const j = JSON.parse(res.raw) as {
            workspace_id?: string;
            id?: string;
            workspace?: { workspace_id?: string };
          };
          const wsId = j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? null;
          if (!wsId) throw new Error(`workspace_id absent pour burst-${String(idx + 1)}`);
          createdEntries.push({ actor, wsId });
          return { actor, wsId };
        }),
      );

      const b0 = burstCreated[0];
      const b1 = burstCreated[1];
      const b2 = burstCreated[2];
      if (!b0 || !b1 || !b2) throw new Error("3 entrées burst requises");

      const startOneBurst = async ({ actor, wsId }: { actor: AifmActorSession; wsId: string }) => {
        let lastStatus = 0;
        for (let attempt = 0; attempt < 3; attempt += 1) {
          const res = await aifmPostWorkspaceAction(
            profile,
            actor,
            `/api/v1/console/workspaces/unleash/${wsId}/start`,
            { reason: "uj05-burst-concurrent" },
          );
          lastStatus = res.status;
          if (
            lastStatus === 200 ||
            (lastStatus !== 502 && lastStatus !== 503 && lastStatus !== 504)
          ) {
            break;
          }
          await new Promise((r) => setTimeout(r, 2_000));
        }
        return lastStatus;
      };

      // Sur QA (3 worker nodes), les 3 pods gVisor (3×100m CPU req) démarrent en parallèle pur.
      // Sur DEV (2 worker nodes avec ovtp-local-llm actif, ~275m CPU libres), on démarre #1+#2 en parallèle,
      // puis #3 dès le Kill-Switch #2 libère 100m (couvrant les 3 acteurs sans jamais toucher ovtp-local-llm).
      const isDevHeadroom = profile.env === "dev";
      const startResults = isDevHeadroom
        ? [...(await Promise.all([startOneBurst(b0), startOneBurst(b1)])), 0]
        : await Promise.all(burstCreated.map(startOneBurst));
      expect(startResults.slice(0, isDevHeadroom ? 2 : 3)).toEqual(
        isDevHeadroom ? [200, 200] : [200, 200, 200],
      );

      const initialStarted = isDevHeadroom ? [b0, b1] : burstCreated;
      const initialPods = initialStarted.map(({ wsId }) => {
        const pod = getWorkspacePods(profile, wsId)[0];
        if (!pod) throw new Error(`Pod gVisor introuvable pour ${wsId}`);
        expect(pod.phase).toBe("Running");
        expect(pod.ready).toBe(true);
        expect(pod.runtimeClassName).toBe("gvisor");
        return pod;
      });
      burstPodNames = initialPods.map((p) => p.name);

      // Ouvrir #1 sur sa propre page et #2 DIRECTEMENT SUR LA PAGE ENREGISTRÉE pour filmer le Kill-Switch !
      const ui1Page = await b0.actor.context.newPage();
      const [ui1] = await Promise.all([
        openConfinedUiOnPage(profile, b0.actor, b0.actor.context, ui1Page, b0.wsId),
        openConfinedUiOnPage(profile, b1.actor, persistentActor.context, recordedPage, b1.wsId),
      ]);

      await studio.narrate(
        recordedPage,
        "Burst 3 Pods gVisor Running Ready en Parallèle",
        "3 Concurrent gVisor Pods Running Ready",
        "Les 3 ateliers éphémères tournent en parallèle sous gVisor derrière ws-ai-guard* (vue de #2).",
        "All 3 ephemeral workshops run concurrently in gVisor behind ws-ai-guard* (viewing #2 live).",
        2_800,
      );

      // Kill-Switch CHIRURGICAL sur #2 UNIQUEMENT -> bascule remote-auth-gate visible à l'écran !
      const kill2Status = await killWorkspaceViaActor(
        profile,
        b1.actor,
        b1.wsId,
        "uj05-surgical-kill-switch-instance-2",
      );
      expect(kill2Status).toBe(200);
      await expect(recordedPage.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });

      if (isDevHeadroom) {
        await waitWorkspacePodsAbsent(profile, b1.wsId, 30);
        startResults[2] = await startOneBurst(b2);
        expect(startResults[2]).toBe(200);
        const pod2 = getWorkspacePods(profile, b2.wsId)[0];
        if (!pod2) throw new Error(`Pod gVisor introuvable pour ${b2.wsId}`);
        expect(pod2.phase).toBe("Running");
        expect(pod2.ready).toBe(true);
        expect(pod2.runtimeClassName).toBe("gvisor");
        burstPodNames.push(pod2.name);
      }
      expect(startResults).toEqual([200, 200, 200]);
      expect(new Set(burstPodNames).size).toBe(3);

      // Vérifier que #1 et #3 restent 100 % vivants et répondent 200 !
      const alive1 = await ui1Page.evaluate(async (basePath: string) => {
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
      await ui1Page.close();

      await studio.narrate(
        recordedPage,
        "Kill-Switch Chirurgical #2 : #1 et #3 Restent Vivants",
        "Surgical Kill-Switch on #2: #1 and #3 Stay Alive",
        "L'atelier #2 bascule sur remote-auth-gate instantanément ; #1 (HTTP 200) et #3 restent actifs.",
        "Workshop #2 immediately locks to remote-auth-gate while #1 (HTTP 200) and #3 keep running.",
        2_800,
      );

      // Teardown propre #1 & #3 + purge PVC dédiée `*-workspaces`
      await Promise.all([
        killWorkspaceViaActor(profile, b0.actor, b0.wsId, "uj05-burst-teardown-1"),
        killWorkspaceViaActor(profile, b2.actor, b2.wsId, "uj05-burst-teardown-3"),
      ]);
      for (const { wsId } of burstCreated) {
        await waitWorkspacePodsAbsent(profile, wsId);
        deleteWorkspaceOnlyPvcs(profile, wsId);
        expect(getWorkspacePods(profile, wsId).filter((p) => p.phase === "Running").length).toBe(0);
        expect(getWorkspacePvcs(profile, wsId).length).toBe(0);
      }

      // =========================================================================
      // PARTIE B : AGENT ASSISTANT PERSISTANT (`admin`, F5 + GuardPort + Session 2 + Pod Restart)
      // =========================================================================
      const persistCreateRes = await aifmPostWorkspaceAction(
        profile,
        persistentActor,
        "/api/v1/console/workspaces/unleash",
        {
          label: `e2e-${studio.runId}-Agent-Assistant`,
          ...(persistentActor.dataWorkspaceId
            ? { data_workspace_id: persistentActor.dataWorkspaceId }
            : {}),
          resources: {
            cpu_millicores: 500,
            memory_mib: 512,
            storage_gib: 1,
            pids_limit: 256,
          },
        },
      );
      expect([200, 201]).toContain(persistCreateRes.status);
      const persistJson = JSON.parse(persistCreateRes.raw) as {
        workspace_id?: string;
        id?: string;
        workspace?: { workspace_id?: string };
      };
      const persistId =
        persistJson.workspace_id ?? persistJson.workspace?.workspace_id ?? persistJson.id ?? null;
      if (!persistId) throw new Error("workspace_id absent pour Agent-Assistant");
      createdEntries.push({ actor: persistentActor, wsId: persistId });

      const pStart1 = await aifmPostWorkspaceAction(
        profile,
        persistentActor,
        `/api/v1/console/workspaces/unleash/${persistId}/start`,
        { reason: "uj05-persistent-start-1" },
      );
      expect(pStart1.status).toBe(200);
      const podBefore = getWorkspacePods(profile, persistId)[0];
      if (!podBefore) throw new Error(`Pod persistant introuvable avant pause pour ${persistId}`);
      expect(podBefore.ready).toBe(true);
      expect(podBefore.runtimeClassName).toBe("gvisor");
      persistentPodUidBefore = podBefore.uid;

      // Ouvrir l'Agent Assistant Persistant DIRECTEMENT SUR LA PAGE ENREGISTRÉE
      const pUi1 = await openConfinedUiOnPage(
        profile,
        persistentActor,
        persistentActor.context,
        recordedPage,
        persistId,
      );
      await expect(recordedPage.getByTestId("persistent-workspace-guard-pill")).toBeVisible();
      await expect(recordedPage.getByTestId("persistent-workspace-c14-pill")).toBeVisible();

      await studio.narrate(
        recordedPage,
        "Agent Assistant Persistant Démarré (Pod UID #1)",
        "Persistent Assistant Agent Started (Pod UID #1)",
        "L'Agent Assistant Persistant s'ouvre sur son volume PVC dédié avec GuardPort v1.1 et C14.",
        "The Persistent Assistant opens on its dedicated PVC volume with GuardPort v1.1 and C14 active.",
        2_800,
      );

      // Tâche #1 + survie F5
      const task1Project = `e2e-${studio.runId}-Assistant-Tache1`;
      await navigateSpace(recordedPage, /^Vue d[’']ensemble$/i);
      const t1Input = recordedPage.getByLabel(/Nom du projet/i).first();
      if (!(await t1Input.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await recordedPage
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(t1Input).toBeVisible({ timeout: 15_000 });
      await studio.typeHuman(recordedPage, t1Input, task1Project);
      const [task1Resp] = await Promise.all([
        recordedPage.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject"), {
          timeout: 25_000,
        }),
        recordedPage
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(task1Resp.status()).toBe(200);
      await expect(recordedPage.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });

      await recordedPage.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(recordedPage);
      await navigateSpace(recordedPage, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(recordedPage, task1Project);
      await expect(recordedPage.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });

      await studio.narrate(
        recordedPage,
        "Tâche #1 Persistée après F5",
        "Task #1 Persisted Across F5 Reload",
        "La Tâche #1 survit au rechargement F5 dans le stockage SQLite confiné de l'Agent Assistant.",
        "Task #1 survives an F5 reload inside the Assistant Agent's confined SQLite ledger.",
        2_400,
      );

      // Gouvernance GuardPort v1.1 / Sécurité & Garde dans l'atelier confiné
      await navigateSpace(recordedPage, /^Paramètres$/i);
      const secTab = recordedPage.getByRole("tab", { name: /Sécurité & Garde/i }).first();
      await expect(secTab).toBeVisible({ timeout: 15_000 });
      await secTab.click();

      const inspectGuardBtn = recordedPage.getByTestId("structured-detail-open-guard");
      if (await inspectGuardBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await inspectGuardBtn.click();
        const guardModal = recordedPage.getByTestId("structured-detail-modal");
        await expect(guardModal).toBeVisible({ timeout: 10_000 });
        await studio.narrate(
          recordedPage,
          "GuardPort v1.1 & Santé Sécurité dans l'Atelier Confiné",
          "GuardPort v1.1 & Security Health Inside Confined Workspace",
          "L'inspection GuardPort v1.1 affiche l'état temps réel de la garde et des politiques actives.",
          "GuardPort v1.1 inspection displays live guard health, mapping profile, and active policies.",
          2_400,
        );
        await recordedPage.keyboard.press("Escape");
        await expect(guardModal).toHaveCount(0);
      }

      const suspendDisclosure = recordedPage.getByText(/Suspension d[’']un sujet/i).first();
      await expect(suspendDisclosure).toBeVisible({ timeout: 15_000 });
      await suspendDisclosure.click();
      const testSubjectId = randomUUID();
      const subjectKindSelect = recordedPage.getByLabel("Type de sujet à suspendre");
      if (await subjectKindSelect.isVisible({ timeout: 2_500 }).catch(() => false)) {
        await subjectKindSelect.selectOption("agent");
        await studio.typeHuman(
          recordedPage,
          recordedPage.getByLabel(/Identifiant du sujet/i).first(),
          testSubjectId,
        );
        const [suspendResp] = await Promise.all([
          recordedPage.waitForResponse(
            (res) => res.url().includes("/api/v1/command/SuspendSubject"),
            { timeout: 25_000 },
          ),
          recordedPage
            .getByRole("button", { name: /^Suspendre le sujet$/i })
            .first()
            .click({ timeout: 15_000 }),
        ]);
        guardSuspendStatus = suspendResp.status();
      } else {
        // Image worker antérieure à AUD-P5-UNLEASH-009 : soumission directe API GuardPort sur le proxy confiné
        guardSuspendStatus = await recordedPage.evaluate(
          async ({ basePath, sid }) => {
            const st = (await (
              await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
            ).json()) as { csrf_token: string };
            const r = await fetch(`${basePath}/api/v1/command/SuspendSubject`, {
              method: "POST",
              credentials: "same-origin",
              headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
              body: JSON.stringify({
                command_id: crypto.randomUUID(),
                aggregate_id: sid,
                project_id: null,
                expected_revision: 0,
                payload: {
                  subject_kind: "agent",
                  subject_id: sid,
                  scope_kind: "global",
                  scope_id: "global",
                  reason: "Suspension préventive GuardPort Film 05",
                },
              }),
            });
            return r.status;
          },
          { basePath: pUi1.uiBasePath, sid: testSubjectId },
        );
      }
      expect(guardSuspendStatus).toBe(200);

      // Reprise propre du sujet suspendu pour laisser l'état propre
      guardResumeStatus = await recordedPage.evaluate(
        async ({ basePath, sid }) => {
          const st = (await (
            await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
          ).json()) as { csrf_token: string };
          const r = await fetch(`${basePath}/api/v1/command/ResumeSubject`, {
            method: "POST",
            credentials: "same-origin",
            headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
            body: JSON.stringify({
              command_id: crypto.randomUUID(),
              aggregate_id: sid,
              project_id: null,
              expected_revision: 1,
              payload: {
                subject_kind: "agent",
                subject_id: sid,
                scope_kind: "global",
                scope_id: "global",
                reason: "Nettoyage fin démo Film 05",
              },
            }),
          });
          return r.status;
        },
        { basePath: pUi1.uiBasePath, sid: testSubjectId },
      );
      expect(guardResumeStatus).toBe(200);

      // Survie Session 2 indépendante (nouveau BrowserContext + nouveau ticket ui-session)
      const ctx2 = await browser.newContext({
        viewport: { width: 1440, height: 900 },
        ignoreHTTPSErrors: true,
      });
      const page2 = await ctx2.newPage();
      await openConfinedUiOnPage(profile, persistentActor, ctx2, page2, persistId);
      await navigateSpace(page2, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(page2, task1Project);
      await expect(page2.getByText(task1Project).first()).toBeVisible({ timeout: 20_000 });
      await ctx2.close();

      await studio.narrate(
        recordedPage,
        "GuardPort v1.1, Session 2 & Pause Réelle du Pod",
        "GuardPort v1.1, Session 2 & Real Pod Pause",
        "La gouvernance GuardPort et la Session 2 sont validées : nous mettons maintenant le pod en pause.",
        "GuardPort governance and Session 2 pass: we now pause the pod while keeping its PVC Bound.",
        2_600,
      );

      // Redémarrage RÉEL du Pod : pause -> Pod détruit + PVC reste Bound -> start -> NOUVEAU Pod UID !
      const pauseRes = await aifmPostWorkspaceAction(
        profile,
        persistentActor,
        `/api/v1/console/workspaces/unleash/${persistId}/pause`,
        { reason: "uj05-persistent-pod-restart" },
      );
      expect(pauseRes.status).toBe(200);
      await waitWorkspacePodsAbsent(profile, persistId);
      const pvcsOnPause = getWorkspacePvcs(profile, persistId);
      persistentPvcKeptBoundOnPause = pvcsOnPause.some((p) => p.phase === "Bound");
      expect(persistentPvcKeptBoundOnPause).toBe(true);

      const pStart2 = await aifmPostWorkspaceAction(
        profile,
        persistentActor,
        `/api/v1/console/workspaces/unleash/${persistId}/start`,
        { reason: "uj05-persistent-resume-after-pause" },
      );
      expect(pStart2.status).toBe(200);
      const podAfter = getWorkspacePods(profile, persistId)[0];
      if (!podAfter) throw new Error(`Pod persistant introuvable après reprise pour ${persistId}`);
      expect(podAfter.ready).toBe(true);
      persistentPodUidAfter = podAfter.uid;
      expect(persistentPodUidAfter).not.toBe(persistentPodUidBefore);

      // Rouvrir SUR LA PAGE ENREGISTRÉE : Tâche #1 intacte sur nouveau Pod UID + Tâche #2 !
      const pUi3 = await openConfinedUiOnPage(
        profile,
        persistentActor,
        persistentActor.context,
        recordedPage,
        persistId,
      );
      await navigateSpace(recordedPage, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(recordedPage, task1Project);
      await expect(recordedPage.getByText(task1Project).first()).toBeVisible({ timeout: 25_000 });

      await studio.narrate(
        recordedPage,
        "Nouveau Pod UID Démarré : Tâche #1 Intacte",
        "New Pod UID Running: Task #1 Intact",
        "Le nouveau pod gVisor remonte le même PVC Bound : la Tâche #1 réapparaît intacte à l'écran.",
        "The replacement gVisor pod mounts the same Bound PVC: Task #1 returns intact on screen.",
        2_800,
      );

      const task2Project = `e2e-${studio.runId}-Assistant-Tache2`;
      const t2Input = recordedPage.getByLabel(/Nom du projet/i).first();
      if (!(await t2Input.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await recordedPage
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(t2Input).toBeVisible({ timeout: 15_000 });
      await studio.typeHuman(recordedPage, t2Input, task2Project);
      const [task2Resp] = await Promise.all([
        recordedPage.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject"), {
          timeout: 25_000,
        }),
        recordedPage
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(task2Resp.status()).toBe(200);

      const persistedList = await recordedPage.evaluate(async (basePath: string) => {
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

      await studio.narrate(
        recordedPage,
        "Tâche #2 Confirmée & Teardown Zéro Résidu",
        "Task #2 Confirmed & Zero-Residue Teardown",
        "Tâches #1 et #2 coexistent en SQLite ; nous détruisons l'atelier pour finir à 0 pod et 0 PVC.",
        "Both Task #1 and Task #2 coexist in SQLite; clean teardown leaves zero residual pods or PVCs.",
        2_800,
      );

      // Arrêt / destruction explicite propre (0 Pod & 0 PVC *-workspaces résiduel)
      const destroyStatus = await killWorkspaceViaActor(
        profile,
        persistentActor,
        persistId,
        "uj05-persistent-clean-destroy",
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

      // VictoriaLogs (0 secret)
      const vlogsBurst = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${burstReqId}-1" _time:25m`,
        1,
        20,
      );
      expect(vlogsBurst.secretLeaks).toBe(0);

      studio.recordProbe({
        action: "interconnexion_unleash_ai_guard_proxy_burst_persistant",
        layer1_front:
          "AIFM -> AI-Guard burst 3 concurrent (alice/admin-a/admin-entreprise-a) + surgical kill #2 + persistent Agent Assistant (admin) + GuardPort",
        layer2_backend_http_sse: {
          burstStartStatuses: startResults,
          kill2Status,
          sibling1AliveStatus: alive1,
          guardSuspendStatus,
          guardResumeStatus,
          pauseStatus: pauseRes.status,
          resumeStatus: pStart2.status,
          destroyStatus,
        },
        layer3_external_persistent: {
          burstPodNames,
          persistentPodUidBefore,
          persistentPodUidAfter,
          persistentPvcKeptBoundOnPause,
          leftoverPods: leftoverPods.length,
          leftoverPvcs: leftoverPvcs.length,
          vlogsBurstHits: vlogsBurst.totalHits,
          vlogsSecretLeaks: vlogsBurst.secretLeaks,
        },
        layer4_ui_return: {
          surgicalKillIsolatedInstance2: true,
          guardPortSubjectGovernanceVerified: true,
          task1SurvivedRestart,
        },
        layer5_persistence_f5_and_2nd_session: {
          f5Verified: true,
          session2Verified: true,
          realPodRestartVerified: true,
        },
      });
    } finally {
      for (const entry of createdEntries) {
        await killWorkspaceViaActor(profile, entry.actor, entry.wsId, "uj05-finally-cleanup");
        await waitWorkspacePodsAbsent(profile, entry.wsId, 20);
        deleteWorkspaceOnlyPvcs(profile, entry.wsId);
      }
      await Promise.all(burstActors.map((a) => a.context.close().catch(() => {})));
    }

    await studio.finalize([
      `Film 05 PASS (${profile.campaign}) : Burst 3 gVisor + Kill-Switch #2 (#1/#3 vivants) + Assistant Persistant (F5, GuardPort, Session 2, Pod restart nouveau UID/PVC Bound) + 0 Pod/PVC résiduel & 0 secret VictoriaLogs.`,
    ]);
  });
});
