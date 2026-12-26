// SPDX-License-Identifier: Apache-2.0
/**
 * Film 13 — Kill-Switch Chirurgical sur Workspace B Laissant Workspace D 100 % Intact (Standard v5.3).
 * Promu de `e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts` + `e2e/pass3/20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts`.
 *
 * Preuves 5 couches (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` probes only) :
 * - Pop simultané Workspace B (`alice`, `workspaceIndex=0`) + Workspace D (`admin-a`, `workspaceIndex=1`),
 *   2 pods gVisor Running Ready en parallèle derrière `ws-ai-guard*`.
 * - Projet témoin créé & persisté après F5 dans B (filmé sur la page enregistrée) et dans D (isolé, 0 fuite de B).
 * - Kill-Switch chirurgical sur B UNIQUEMENT -> B bascule instantanément sur `remote-auth-gate` à l'écran
 *   (`0` tempête SSE, pod B détruit, PVC B `*-workspaces` purgé).
 * - Bascule de la page enregistrée sur D -> D est 100 % vivant, répond HTTP 200, conserve son projet témoin D
 *   après F5 et accepte une nouvelle écriture post-kill de B !
 * - Teardown propre de D -> `0` Pod résiduel & `0` PVC `*-workspaces` résiduel (JAMAIS `truenas-nfs-qa`) + VictoriaLogs `0` secret.
 */

import { randomBytes } from "node:crypto";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";
import {
  assertAiGuardReady,
  humanPause,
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
  workspaceIndex: number,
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
    await killWorkspaceViaActor(profile, actorObj, staleId, "uj13-pre-run-cleanup");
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

test.describe("User Journey 13 — Kill-Switch Chirurgical Workspace B Laissant Workspace D Intact", () => {
  test("Pop simultané B + D, projets témoins, Kill-Switch B (remote-auth-gate, 0 tempête SSE) & survie intégrale D + F5", async ({
    browser,
  }) => {
    test.setTimeout(420_000);
    const profile = loadActiveProfile();
    const guardReady = assertAiGuardReady(profile);
    expect(guardReady.runningReadyPods).toBe(guardReady.totalPods);

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "13-kill-switch-workspace-b-intact-workspace-d",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "qualif+demo",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass5/06-dynamic-pop-burst-ephemeral-and-persistent-assistant.spec.ts + e2e/pass3/20-proxy-ws-ai-guard-vlogs-8hops-kill.spec.ts",
        title_fr: "13 — Kill-Switch Chirurgical : Workspace B Coupé, Workspace D 100 % Intact",
        title_en: "13 — Surgical Kill-Switch: Workspace B Terminated, Workspace D 100% Intact",
        persona_fr: "Sébastien Blanc — RSSI, Astérive Systèmes",
        persona_en: "Sébastien Blanc — CISO, Astérive Systèmes",
        promise_fr:
          "Déclencher un Kill-Switch chirurgical sur Workspace B en cas d'incident sans jamais perturber Workspace D : B bascule immédiatement sur remote-auth-gate tandis que D reste vivant et persiste.",
        promise_en:
          "Trigger a surgical Kill-Switch on Workspace B during an incident without disturbing Workspace D: B locks immediately to remote-auth-gate while D stays alive and persists across F5.",
        magic_moments_fr: [
          "Deux ateliers gVisor simultanés (Workspace B alice & Workspace D admin-a) créent chacun leur projet témoin",
          "Kill-Switch chirurgical sur B : remote-auth-gate instantané à l'écran, 0 tempête SSE et pod B terminé",
          "Bascule en direct sur Workspace D : toujours 100 % vivant, répond HTTP 200 et conserve son projet après F5",
          "Écriture d'un second projet sur D après la mort de B puis teardown propre à 0 pod et 0 PVC résiduel",
        ],
        magic_moments_en: [
          "Two concurrent gVisor workshops (Workspace B alice & Workspace D admin-a) each create a witness project",
          "Surgical Kill-Switch on B: instant remote-auth-gate on screen, zero SSE storm, and Pod B terminated",
          "Live switch to Workspace D: still 100% alive, answers HTTP 200, and keeps its project across F5",
          "Second project written in D after B's termination followed by clean 0-Pod and 0-PVC teardown",
        ],
        limits_tested_fr: [
          "Zéro tempête de reconnexion SSE après révocation de B (sseRevokedDelta <= 1)",
          "Zéro fuite du projet B dans le SQLite isolé de D et UID du pod D inchangé pendant l'arrêt de B",
          "Zéro Pod ni PVC *-workspaces résiduel après teardown et 0 secret dans VictoriaLogs",
        ],
        limits_tested_en: [
          "Zero SSE reconnect storm after Workspace B revocation (sseRevokedDelta <= 1)",
          "Zero leakage of B's project into D's isolated SQLite and unchanged Pod D UID during B's kill",
          "Zero residual Pods or *-workspaces PVCs after teardown and zero VictoriaLogs secret leaks",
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

    // Acteur B (`alice`, workspaceIndex=0) possède le contexte/page enregistré ; Acteur D (`admin-a`, workspaceIndex=1)
    const actorB = await openAifmActorSession(browser, profile, "alice", 0, studio);
    const recordedPage = actorB.page;
    const actorD = await openAifmActorSession(browser, profile, "admin-a", 1);

    await studio.narrate(
      recordedPage,
      "Console AIFM : Préparation Workspaces B & D",
      "AIFM Console: Preparing Workspaces B & D",
      "Sébastien prépare deux ateliers confinés simultanés (Workspace B et Workspace D) sous AI-Guard.",
      "Sébastien prepares two concurrent confined workshops (Workspace B and Workspace D) under AI-Guard.",
      2_600,
    );

    const createdEntries: Array<{ actor: AifmActorSession; wsId: string }> = [];
    const reqIdB = `req_uj13_${profile.env}_${randomBytes(4).toString("hex")}_b`;
    let activeWsBId = "";
    let killBTriggered = false;
    let sseRevokedOnB = 0;
    const badBeforeKillB: string[] = [];

    recordedPage.on("response", (res) => {
      const url = res.url();
      if (!url.includes("/ui-proxy/workspaces/")) return;
      if (!killBTriggered && res.status() >= 400) {
        badBeforeKillB.push(`${String(res.status())} ${new URL(url).pathname}`);
      }
      if (
        killBTriggered &&
        activeWsBId &&
        url.includes(`/ui-proxy/workspaces/${activeWsBId}/api/v1/events`) &&
        [401, 403, 410, 502, 503].includes(res.status())
      ) {
        sseRevokedOnB += 1;
      }
    });

    try {
      // 1. Pop & démarrage simultané de Workspace B (`alice`) et Workspace D (`admin-a`)
      const [createBRes, createDRes] = await Promise.all([
        aifmPostWorkspaceAction(
          profile,
          actorB,
          "/api/v1/console/workspaces/unleash",
          {
            label: `e2e-${studio.runId}-WS-B`,
            ...(actorB.dataWorkspaceId ? { data_workspace_id: actorB.dataWorkspaceId } : {}),
            resources: {
              cpu_millicores: 500,
              memory_mib: 512,
              storage_gib: 1,
              pids_limit: 256,
            },
          },
          { "x-request-id": reqIdB },
        ),
        aifmPostWorkspaceAction(profile, actorD, "/api/v1/console/workspaces/unleash", {
          label: `e2e-${studio.runId}-WS-D`,
          ...(actorD.dataWorkspaceId ? { data_workspace_id: actorD.dataWorkspaceId } : {}),
          resources: {
            cpu_millicores: 500,
            memory_mib: 512,
            storage_gib: 1,
            pids_limit: 256,
          },
        }),
      ]);
      expect([200, 201], `create B failed: ${createBRes.raw.slice(0, 300)}`).toContain(
        createBRes.status,
      );
      expect([200, 201], `create D failed: ${createDRes.raw.slice(0, 300)}`).toContain(
        createDRes.status,
      );

      const parseWsId = (raw: string): string => {
        const j = JSON.parse(raw) as {
          workspace_id?: string;
          id?: string;
          workspace?: { workspace_id?: string };
        };
        const id = j.workspace_id ?? j.workspace?.workspace_id ?? j.id ?? "";
        if (!id) throw new Error(`workspace_id absent dans: ${raw.slice(0, 200)}`);
        return id;
      };
      const wsBId = parseWsId(createBRes.raw);
      activeWsBId = wsBId;
      const wsDId = parseWsId(createDRes.raw);
      createdEntries.push({ actor: actorB, wsId: wsBId }, { actor: actorD, wsId: wsDId });

      const [startB, startD] = await Promise.all([
        aifmPostWorkspaceAction(
          profile,
          actorB,
          `/api/v1/console/workspaces/unleash/${wsBId}/start`,
          { reason: "uj13-start-b" },
        ),
        aifmPostWorkspaceAction(
          profile,
          actorD,
          `/api/v1/console/workspaces/unleash/${wsDId}/start`,
          { reason: "uj13-start-d" },
        ),
      ]);
      expect([startB.status, startD.status]).toEqual([200, 200]);

      const podB = getWorkspacePods(profile, wsBId)[0];
      const podD = getWorkspacePods(profile, wsDId)[0];
      if (!podB || !podD) throw new Error("Pods gVisor B et D introuvables");
      expect(podB.phase).toBe("Running");
      expect(podB.ready).toBe(true);
      expect(podB.runtimeClassName).toBe("gvisor");
      expect(podD.phase).toBe("Running");
      expect(podD.ready).toBe(true);
      expect(podD.runtimeClassName).toBe("gvisor");
      expect(podB.name).not.toBe(podD.name);
      const podDUidBefore = podD.uid;

      await studio.narrate(
        recordedPage,
        "Workspaces B & D Démarrés Simultanément (gVisor)",
        "Workspaces B & D Running Concurrently (gVisor)",
        "Deux pods gVisor distincts tournent en parallèle : Workspace B (alice) et Workspace D (admin-a).",
        "Two distinct gVisor pods run concurrently: Workspace B (alice) and Workspace D (admin-a).",
        2_400,
      );

      // 2. Ouvrir Workspace B SUR LA PAGE ENREGISTRÉE et Workspace D en parallèle dans actorD.context
      const pageD = await actorD.context.newPage();
      const [, uiD] = await Promise.all([
        openConfinedUiOnPage(profile, actorB, actorB.context, recordedPage, wsBId),
        openConfinedUiOnPage(profile, actorD, actorD.context, pageD, wsDId),
      ]);

      // Créer projet témoin dans Workspace B (filmé sur la page enregistrée) + F5
      const projectB = `e2e-${studio.runId}-Temoin-Workspace-B`;
      const inputB = recordedPage.getByLabel(/Nom du projet/i).first();
      if (!(await inputB.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await recordedPage
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(inputB).toBeVisible({ timeout: 15_000 });
      await studio.typeHuman(recordedPage, inputB, projectB);
      const [createProjB] = await Promise.all([
        recordedPage.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject")),
        recordedPage
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(createProjB.status()).toBe(200);
      await expect(recordedPage.getByText(projectB).first()).toBeVisible({ timeout: 20_000 });

      await recordedPage.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(recordedPage);
      await expect(recordedPage.getByText(projectB).first()).toBeVisible({ timeout: 20_000 });

      await studio.narrate(
        recordedPage,
        "Workspace B Actif & Projet Témoin B Persisté",
        "Workspace B Active & Witness Project B Persisted",
        "Dans Workspace B, le projet témoin B est créé et confirmé après rechargement F5.",
        "Inside Workspace B, witness project B is created and confirmed intact after an F5 reload.",
        2_800,
      );

      // Créer projet témoin dans Workspace D (session concurrente isolée) + F5 + 0 fuite de B
      const projectD = `e2e-${studio.runId}-Temoin-Workspace-D`;
      const inputD = pageD.getByLabel(/Nom du projet/i).first();
      if (!(await inputD.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await pageD
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(inputD).toBeVisible({ timeout: 15_000 });
      await inputD.fill(projectD);
      const [createProjD] = await Promise.all([
        pageD.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject")),
        pageD
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(createProjD.status()).toBe(200);
      await expect(pageD.getByText(projectD).first()).toBeVisible({ timeout: 20_000 });
      await expect(pageD.getByText(projectB)).toHaveCount(0);

      expect(badBeforeKillB).toEqual([]);

      await studio.narrate(
        recordedPage,
        "Workspace D Actif en Parallèle — Déclenchement Kill-Switch B",
        "Workspace D Running in Parallel — Triggering Kill-Switch B",
        "Workspace D tourne en parallèle avec son projet D ; nous déclenchons le Kill-Switch sur B seul.",
        "Workspace D runs concurrently with project D; we now trigger the surgical Kill-Switch on B alone.",
        2_400,
      );

      // 3. Déclenchement Kill-Switch CHIRURGICAL sur Workspace B UNIQUEMENT !
      killBTriggered = true;
      const kt0 = Date.now();
      const killBStatus = await killWorkspaceViaActor(
        profile,
        actorB,
        wsBId,
        "uj13-surgical-kill-workspace-b-only",
      );
      expect(killBStatus).toBe(200);
      const killBMs = Date.now() - kt0;

      // B bascule immédiatement sur remote-auth-gate SUR LA PAGE ENREGISTRÉE (`0` tempête SSE)
      await expect(recordedPage.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 25_000 });
      const sseAfterGate = sseRevokedOnB;
      await humanPause(recordedPage, 1_800);
      const sseDeltaAfterGate = sseRevokedOnB - sseAfterGate;
      expect(sseDeltaAfterGate).toBeLessThanOrEqual(1);

      await waitWorkspacePodsAbsent(profile, wsBId);
      deleteWorkspaceOnlyPvcs(profile, wsBId);
      const leftoverPodsB = getWorkspacePods(profile, wsBId).filter((p) => p.phase === "Running");
      const leftoverPvcsB = getWorkspacePvcs(profile, wsBId);
      expect(leftoverPodsB.length).toBe(0);
      expect(leftoverPvcsB.length).toBe(0);

      await studio.narrate(
        recordedPage,
        "Kill-Switch B Exécuté : Portail Fermé & 0 Tempête SSE",
        "Kill-Switch B Executed: Auth Gate & Zero SSE Storm",
        "Workspace B bascule instantanément sur remote-auth-gate : 0 tempête SSE et pod B terminé.",
        "Workspace B locks immediately to remote-auth-gate with zero SSE storm and Pod B terminated.",
        3_000,
      );

      // 4. Vérifier que Workspace D est 100 % VIVANT (même Pod UID, HTTP 200, projet D intact) !
      const podDAfterKillB = getWorkspacePods(profile, wsDId)[0];
      expect(podDAfterKillB?.phase).toBe("Running");
      expect(podDAfterKillB?.ready).toBe(true);
      expect(podDAfterKillB?.uid).toBe(podDUidBefore);

      const aliveD = await pageD.evaluate(async (basePath: string) => {
        const st = (await (
          await fetch(`${basePath}/api/v1/auth/status`, { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const statusResp = await fetch(`${basePath}/api/v1/query/GetDaemonStatus`, {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        const listResp = await fetch(`${basePath}/api/v1/query/ListProjects`, {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        return {
          daemonStatus: statusResp.status,
          listStatus: listResp.status,
          listRaw: await listResp.text(),
        };
      }, uiD.uiBasePath);
      expect(aliveD.daemonStatus).toBe(200);
      expect(aliveD.listStatus).toBe(200);
      expect(aliveD.listRaw).toContain(projectD);
      expect(aliveD.listRaw).not.toContain(projectB);
      await pageD.close();

      // 5. Basculer la caméra enregistrée (`recordedPage`) sur Workspace D pour filmer sa survie + F5 !
      await openConfinedUiOnPage(profile, actorD, actorB.context, recordedPage, wsDId);
      await navigateSpace(recordedPage, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(recordedPage, projectD);
      await expect(recordedPage.getByText(projectD).first()).toBeVisible({ timeout: 20_000 });
      await expect(recordedPage.getByText(projectB)).toHaveCount(0);

      await studio.narrate(
        recordedPage,
        "Workspace D 100 % Vivant & Projet D Intact",
        "Workspace D 100% Alive & Project D Intact",
        "Bascule en direct sur Workspace D : le pod gVisor D n'a pas bronché et son projet D est intact.",
        "Switching live to Workspace D: Pod D never flinched and witness project D remains intact.",
        3_000,
      );

      // Nouvelle écriture post-Kill-Switch sur D + rechargement F5 filmé à l'écran !
      const projectDPostKill = `e2e-${studio.runId}-Survie-D-PostKillB`;
      const inputDPost = recordedPage.getByLabel(/Nom du projet/i).first();
      if (!(await inputDPost.isVisible({ timeout: 1_500 }).catch(() => false))) {
        await recordedPage
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
      }
      await expect(inputDPost).toBeVisible({ timeout: 15_000 });
      await studio.typeHuman(recordedPage, inputDPost, projectDPostKill);
      const [createPostResp] = await Promise.all([
        recordedPage.waitForResponse((res) => res.url().includes("/api/v1/command/CreateProject"), {
          timeout: 25_000,
        }),
        recordedPage
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click(),
      ]);
      expect(createPostResp.status()).toBe(200);
      await selectAndVerifyProjectInTopBar(recordedPage, projectDPostKill);
      await expect(recordedPage.getByText(projectDPostKill).first()).toBeVisible({
        timeout: 20_000,
      });

      await recordedPage.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(recordedPage);
      await navigateSpace(recordedPage, /^Vue d[’']ensemble$/i);
      await selectAndVerifyProjectInTopBar(recordedPage, projectD);
      await expect(recordedPage.getByText(projectD).first()).toBeVisible({ timeout: 20_000 });
      await selectAndVerifyProjectInTopBar(recordedPage, projectDPostKill);
      await expect(recordedPage.getByText(projectDPostKill).first()).toBeVisible({
        timeout: 20_000,
      });

      await studio.narrate(
        recordedPage,
        "Survie D Prouvée après F5 — Teardown Propre",
        "Workspace D Survival Proven Post-F5 — Clean Teardown",
        "Après F5, les deux projets de D persistent intacts ; nous libérons D à 0 pod et 0 PVC résiduel.",
        "After F5, both projects in D persist intact; we now release D leaving zero residual pods or PVCs.",
        2_800,
      );

      // 6. Teardown propre de Workspace D -> 0 Pod & 0 PVC *-workspaces résiduel !
      const killDStatus = await killWorkspaceViaActor(
        profile,
        actorD,
        wsDId,
        "uj13-clean-teardown-workspace-d",
      );
      expect(killDStatus).toBe(200);
      await waitWorkspacePodsAbsent(profile, wsDId);
      deleteWorkspaceOnlyPvcs(profile, wsDId);
      const leftoverPodsD = getWorkspacePods(profile, wsDId).filter((p) => p.phase === "Running");
      const leftoverPvcsD = getWorkspacePvcs(profile, wsDId);
      expect(leftoverPodsD.length).toBe(0);
      expect(leftoverPvcsD.length).toBe(0);

      // VictoriaLogs (0 secret)
      const vlogs = queryVictoriaLogsWithRetry(
        profile,
        `cluster_env:="${profile.env}" request_id:="${reqIdB}" _time:25m`,
        1,
        20,
      );
      expect(vlogs.secretLeaks).toBe(0);

      studio.recordProbe({
        action: "kill_switch_workspace_b_intact_workspace_d",
        layer1_front:
          "Concurrent Workspace B (alice) + Workspace D (admin-a) -> surgical kill B -> live survival & F5 on D -> 0 residue",
        layer2_backend_http_sse: {
          startStatuses: [startB.status, startD.status],
          killBStatus,
          killBMs,
          sseDeltaAfterGate,
          workspaceDAliveDaemonStatus: aliveD.daemonStatus,
          killDStatus,
        },
        layer3_external_persistent: {
          podBName: podB.name,
          podDName: podD.name,
          podDUidUnchanged: podDAfterKillB?.uid === podDUidBefore,
          leftoverPodsB: leftoverPodsB.length,
          leftoverPvcsB: leftoverPvcsB.length,
          leftoverPodsD: leftoverPodsD.length,
          leftoverPvcsD: leftoverPvcsD.length,
          vlogsHits: vlogs.totalHits,
          vlogsSecretLeaks: vlogs.secretLeaks,
        },
        layer4_ui_return: {
          workspaceBRemoteAuthGateVisible: true,
          workspaceDProjectIntactVisible: true,
          zeroLeakOfBInD: true,
        },
        layer5_persistence_f5_and_2nd_session: {
          workspaceDF5SurvivedPostKillB: true,
          workspaceDPostKillWritePersistedF5: true,
        },
      });
    } finally {
      for (const entry of createdEntries) {
        await killWorkspaceViaActor(profile, entry.actor, entry.wsId, "uj13-finally-cleanup");
        await waitWorkspacePodsAbsent(profile, entry.wsId, 20);
        deleteWorkspaceOnlyPvcs(profile, entry.wsId);
      }
      await actorD.context.close().catch(() => {});
    }

    await studio.finalize([
      `Film 13 PASS (${profile.campaign}) : Kill-Switch chirurgical Workspace B (remote-auth-gate, 0 tempête SSE, pod B détruit) laissant Workspace D 100 % vivant (UID inchangé, écriture post-kill + F5) & 0 Pod/PVC résiduel.`,
    ]);
  });
});
